//! Refactorisations (Ctrl-Alt-V, Ctrl-Alt-C, Ctrl-Alt-M, Ctrl-Alt-N, Ctrl-F6, F6 ; les autres
//! dans `refactor_more`) : les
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
    /// Suppression sûre, intégrer une méthode, monter / descendre des membres, extraire une
    /// interface (`refactor_more`).
    More(super::refactor_more::Dialog),
}

pub(super) enum Done {
    Pick(Kind, Range<usize>, u64),
    Name(Kind, Range<usize>, String, bool, u64),
    Signature(Box<SigDialog>),
    Apply(String, Vec<FileEdits>),
    Move(Box<MoveDialog>),
    Open(PathBuf, usize),
    More(super::refactor_more::Done),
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
    [Cmd::ExtractVariable, Cmd::ExtractConstant, Cmd::ExtractMethod, Cmd::InlineVariable, Cmd::InlineMethod, Cmd::ChangeSignature, Cmd::MoveClass, Cmd::SafeDelete, Cmd::PullMembersUp, Cmd::PushMembersDown, Cmd::ExtractInterface, Cmd::ImportClass].into_iter().find(|c| commands::entry(*c).fr == it.title)
}

/// Écrit un fichier en passant par un fichier temporaire (droits gardés).
pub(super) fn write_file(path: &Path, text: &str) -> bool {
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

/// Le refus d'une refactorisation : une bulle près du curseur, qui disparaît au clic ou à la
/// frappe (le message reste aussi dans la barre d'état).
pub(super) struct Refusal {
    text: String,
    at: egui::Pos2,
    /// Image où la bulle est apparue : la touche ou le clic qui l'a provoquée ne la ferme pas.
    since: u64,
}

impl App {
    /// Le document actif : langage, arbre, texte, sélection (octets), version. Sinon, pourquoi.
    fn refactor_source(&mut self) -> Result<(Language, rf::Tree, String, Range<usize>, u64), &'static str> {
        let t = self.editor().ok_or("Pas de fichier ouvert")?;
        let tree = t.doc.tree().ok_or("Analyse en cours, réessayez dans un instant")?;
        let s = t.doc.primary();
        let sel = t.doc.rope.char_to_byte(s.start())..t.doc.rope.char_to_byte(s.end());
        Ok((t.doc.language, tree, t.doc.rope.to_string(), sel, t.doc.version()))
    }

    /// Un refus : dans la barre d'état et dans une bulle sous le curseur.
    pub(super) fn refuse(&mut self, ctx: &egui::Context, why: String) {
        let at = self.editor().map(|t| t.view.caret_screen).filter(|p| *p != egui::Pos2::ZERO).unwrap_or_else(|| ctx.content_rect().center());
        self.message = Some((why.clone(), true));
        self.refusal = Some(Refusal { text: why, at, since: ctx.cumulative_frame_nr() });
        ctx.request_repaint();
    }

    /// La bulle de refus ; fermée au clic, à la frappe, ou si une fenêtre s'ouvre.
    pub(super) fn refusal_ui(&mut self, ctx: &egui::Context) {
        let Some(r) = &self.refusal else { return };
        let later = ctx.cumulative_frame_nr() > r.since;
        let touched = ctx.input(|i| i.pointer.any_pressed() || i.events.iter().any(|e| matches!(e, egui::Event::Key { pressed: true, .. } | egui::Event::Text(_) | egui::Event::Paste(_))));
        if (later && touched) || !matches!(self.overlay, Overlay::None) {
            self.refusal = None;
            return;
        }
        refusal_bubble(ctx, &r.text, r.at);
    }

    fn refactor_apply(&mut self, ctx: &egui::Context, it: Intention, version: u64) -> bool {
        match self.editor() {
            Some(t) if t.doc.version() == version => {
                t.doc.apply_intention(&it);
                t.view.reveal();
                t.view.focus();
                true
            }
            _ => {
                self.refuse(ctx, t("Le fichier a changé entre-temps : recommencez").into());
                false
            }
        }
    }

    /// Sélectionne `range` (octets) dans l'éditeur actif et le montre.
    fn refactor_select(&mut self, range: Range<usize>) {
        if let Some(t) = self.editor() {
            let (a, b) = (t.doc.rope.byte_to_char(range.start), t.doc.rope.byte_to_char(range.end));
            t.doc.set_cursor(a, false);
            t.doc.set_cursor(b, true);
            t.doc.reveal_cursors();
            t.view.reveal();
        }
    }

    /// Une commande du groupe Refactoriser.
    pub(super) fn refactor(&mut self, ctx: &egui::Context, cmd: Cmd) {
        let (lang, tree, src, sel, version) = match self.refactor_source() {
            Ok(s) => s,
            Err(why) => return self.refuse(ctx, t(why).into()),
        };
        if !rf::supported(lang) {
            return self.refuse(ctx, t("Refactorisations : PHP, JavaScript, TypeScript et Python").into());
        }
        let root = tree.root_node();
        let b = src.as_bytes();
        let fail = |app: &mut Self, why: &'static str| app.refuse(ctx, t(why).into());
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
                // Comme IntelliJ : élargie aux instructions entières, ou à l'expression qui la contient.
                let Some(range) = rf::adjust_method_selection(lang, root, b, sel.clone()) else {
                    return fail(self, "Sélectionnez des instructions entières ou une expression");
                };
                let name = rf::suggest_method(lang, root, b, range.clone());
                match rf::extract_method(lang, root, b, range.clone(), &name) {
                    Ok(_) => {
                        if range != sel {
                            self.refactor_select(range.clone());
                        }
                        self.overlay = Overlay::Refactor(Box::new(Dialog::Name { kind: Kind::Method, range, name, count: 1, all: false, version, fresh: true }));
                    }
                    Err(e) => fail(self, e),
                }
            }
            Cmd::InlineVariable => match rf::inline_variable(lang, root, b, sel.start) {
                Ok(it) => {
                    // Les remplacements (l'affectation retirée n'en est pas un).
                    let n = it.edits.iter().filter(|e| !e.1.is_empty()).count();
                    if self.refactor_apply(ctx, it, version) {
                        self.message = Some((tr!("Variable intégrée ({} usage(s))", n), false));
                    }
                }
                // Comme « Inline » d'IntelliJ : hors d'une variable, la méthode sous le curseur.
                Err("Placez le curseur sur une variable") if rf::inline::inline_offered(lang, root, b, sel.start) => self.start_inline_method(ctx, lang, &tree, &src, sel.start),
                Err(e) => fail(self, e),
            },
            Cmd::InlineMethod => self.start_inline_method(ctx, lang, &tree, &src, sel.start),
            Cmd::SafeDelete => self.start_safe_delete(ctx, lang, &tree, &src, sel.start),
            Cmd::PullMembersUp | Cmd::PushMembersDown => self.start_members(ctx, cmd == Cmd::PullMembersUp, lang, &tree, &src, sel.start),
            Cmd::ExtractInterface => self.start_extract_interface(ctx, lang, &tree, &src, sel.start),
            Cmd::ChangeSignature => self.start_change_signature(ctx, lang, &tree, &src, sel.start),
            Cmd::MoveClass => {
                let Some(path) = self.editor().and_then(|t| t.doc.path.clone()) else {
                    return fail(self, "Enregistrez d'abord le fichier");
                };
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
    fn start_change_signature(&mut self, ctx: &egui::Context, lang: Language, tree: &rf::Tree, src: &str, pos: usize) {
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
            return self.refuse(ctx, t("Placez le curseur dans une fonction ou sur un appel").into());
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
                let (lang, tree, src, _, v) = match self.refactor_source() {
                    Ok(s) => s,
                    Err(why) => return self.refuse(ctx, t(why).into()),
                };
                if v != version {
                    return self.refuse(ctx, t("Le fichier a changé entre-temps : recommencez").into());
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
                let (lang, tree, src, _, v) = match self.refactor_source() {
                    Ok(s) => s,
                    Err(why) => return self.refuse(ctx, t(why).into()),
                };
                if v != version {
                    return self.refuse(ctx, t("Le fichier a changé entre-temps : recommencez").into());
                }
                let (root, b) = (tree.root_node(), src.as_bytes());
                let res = match kind {
                    Kind::Variable => rf::extract_variable(lang, root, b, range, &name, all),
                    Kind::Constant => rf::extract_constant(lang, root, b, range, &name, all),
                    Kind::Method => rf::extract_method(lang, root, b, range, &name),
                };
                match res {
                    Ok(it) => {
                        self.refactor_apply(ctx, it, version);
                    }
                    Err(e) => self.refuse(ctx, t(e).into()),
                }
            }
            Done::Signature(d) => self.run_change_signature(ctx, *d),
            Done::Apply(name, files) => self.apply_file_edits(&name, files),
            Done::Move(m) => self.move_class(ctx, *m),
            Done::More(d) => self.more_done(ctx, d),
        }
    }

    /// Calcule en arrière-plan les remplacements de la déclaration et de tous les appels.
    fn run_change_signature(&mut self, ctx: &egui::Context, d: SigDialog) {
        let params: Vec<rf::NewParam> = d.rows.iter().filter(|r| !r.text.trim().is_empty()).map(|r| rf::NewParam { origin: r.origin, text: r.text.clone(), value: r.value.clone() }).collect();
        if params.iter().any(|p| p.origin.is_none() && p.value.trim().is_empty() && !p.text.contains('=')) {
            return self.refuse(ctx, t("Un paramètre ajouté sans valeur par défaut demande une valeur pour les appels").into());
        }
        let Some(index) = self.indexer.current() else {
            return self.refuse(ctx, t("Indexation en cours…").into());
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
            return self.refuse(ctx, t("Choisissez un autre fichier").into());
        }
        if self.editor().and_then(|t| t.doc.path.clone()) != Some(m.source.clone()) || self.editor().is_none_or(|t| t.doc.version() != m.version) {
            return self.refuse(ctx, t("Le fichier a changé entre-temps : recommencez").into());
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
            return self.refuse(ctx, tr!("Impossible d'écrire {}", target.display()));
        }
        self.indexer.update_file(&self.root, &target);
        let it = Intention { title: "Déplacer la classe dans son fichier…", edits: vec![(m.class.range.clone(), String::new())], caret: None };
        self.refactor_apply(ctx, it, m.version);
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

pub(super) fn centered(ctx: &egui::Context, id: &str, width: f32, add: impl FnOnce(&mut Ui)) -> egui::Response {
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

/// Une fenêtre sous le curseur `at` (ou centrée, sans curseur), gardée dans l'écran : au-dessus
/// de la ligne quand la place manque en dessous. `height` : hauteur estimée.
fn near(ctx: &egui::Context, id: &str, width: f32, height: f32, at: Option<egui::Pos2>, add: impl FnOnce(&mut Ui)) -> egui::Response {
    let Some(at) = at else { return centered(ctx, id, width, add) };
    let screen = ctx.content_rect();
    let width = width.min(screen.width() - 40.0);
    // La hauteur réelle de l'image d'avant, si la fenêtre était déjà là.
    let area = egui::Id::unique(("tenet-refactor-near", id));
    let height = ctx.memory(|m| m.area_rect(area)).map_or(height, |r| r.height());
    let x = at.x.min(screen.right() - width - 28.0).max(screen.left() + 8.0);
    let below = at.y + 4.0;
    // `at` est sous la ligne du curseur : au-dessus, on remonte d'une ligne (environ).
    let y = if below + height > screen.bottom() - 8.0 { (at.y - 26.0 - height).max(screen.top() + 8.0) } else { below };
    egui::Area::new(area)
        .fixed_pos(pos2(x, y))
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            overlay_frame().show(ui, |ui| {
                ui.set_width(width);
                add(ui);
            });
        })
        .response
}

/// La bulle d'un refus, sous le curseur, dans le style des bulles de diagnostic : fond teinté,
/// liseré d'avertissement à gauche.
fn refusal_bubble(ctx: &egui::Context, text: &str, at: egui::Pos2) {
    let screen = ctx.content_rect();
    let pad = vec2(14.0, 9.0);
    let max_w = 460.0f32.min(screen.width() - 32.0);
    let galley = ctx.fonts_mut(|f| f.layout(text.to_string(), FontId::proportional(13.5), theme::TEXT, max_w - pad.x * 2.0 - 4.0));
    let size = galley.size() + pad * 2.0 + vec2(4.0, 0.0);
    let mut min = at + vec2(-8.0, 6.0);
    min.x = min.x.min(screen.right() - size.x - 8.0).max(screen.left() + 8.0);
    if min.y + size.y > screen.bottom() - 8.0 {
        min.y = (at.y - size.y - 30.0).max(screen.top() + 8.0);
    }
    let r = egui::Rect::from_min_size(min, size);
    let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("tenet-refactor-refusal")));
    p.add(egui::Shadow { offset: [0, 10], blur: 28, spread: 0, color: Color32::from_black_alpha(150) }.as_shape(r, 8.0));
    p.rect(r, 8.0, theme::mix(theme::SOLID, theme::WARNING, 0.05), Stroke::new(1.0, theme::BORDER_STRONG), egui::StrokeKind::Inside);
    p.rect_filled(egui::Rect::from_min_size(r.min + vec2(1.0, 1.0), vec2(3.0, r.height() - 2.0)), egui::CornerRadius { nw: 7, sw: 7, ne: 0, se: 0 }, theme::WARNING);
    p.galley(r.min + pad + vec2(4.0, 0.0), galley, theme::TEXT);
}

/// Un champ sur une ligne ; au premier affichage, focus et texte sélectionné (sans le `$`).
pub(super) fn name_field(ui: &mut Ui, id: &str, value: &mut String, fresh: &mut bool, hint: &str) -> egui::Response {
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
/// `at` : la position du curseur à l'écran, où s'ouvrent les fenêtres de nom, de signature et
/// de déplacement (centrées sans curseur).
pub(super) fn show(ctx: &egui::Context, root: &Path, dialog: &mut Dialog, at: Option<egui::Pos2>) -> Option<Done> {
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
            near(ctx, "refactor-name", 480.0, if *count > 1 { 120.0 } else { 92.0 }, at, |ui| {
                ui.label(RichText::new(t(kind.title())).size(12.0).color(theme::MUTED));
                name_field(ui, "refactor-name-field", name, fresh, t("Nom"));
                if *count > 1 {
                    ui.add_space(4.0);
                    crate::widgets::checkbox(ui, all, tr!("Remplacer les {} occurrences (Alt-A)", count));
                }
                ui.label(RichText::new(t("Entrée : extraire — Échap : annuler")).size(11.5).color(theme::FAINT));
            });
            enter.then(|| Done::Name(*kind, range.clone(), name.clone(), *all, *version))
        }
        Dialog::Signature(d) => signature_ui(ctx, d, at),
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
            near(ctx, "refactor-move", 560.0, 110.0, at, |ui| {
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
        Dialog::More(d) => super::refactor_more::show(ctx, root, d, at).map(Done::More),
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

fn signature_ui(ctx: &egui::Context, d: &mut SigDialog, at: Option<egui::Pos2>) -> Option<Done> {
    let enter = ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Enter));
    let mut go = enter;
    let mut action: Option<(usize, i32)> = None; // (ligne, -1 monter / 1 descendre / 0 retirer)
    let mut add = false;
    near(ctx, "refactor-signature", 640.0, 200.0 + 30.0 * d.rows.len() as f32, at, |ui| {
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

#[cfg(test)]
mod tests {
    use super::super::bench::Harness;
    use super::*;
    use egui::{Key, Modifiers};
    use std::time::Duration;

    const SRC: &str = "<?php\nclass Clients {\n    public function liste($a)\n    {\n        $x = $a + 1;\n        $y = $x * 2;\n        return $y;\n    }\n}\n";

    /// Sélectionne de `from` (inclus) à `to` (exclu), deux bouts du texte, puis une image.
    fn select(h: &mut Harness, from: &str, to: &str) {
        let a = SRC.find(from).unwrap();
        let b = SRC.find(to).unwrap() + to.len();
        let t = h.app.editor().unwrap();
        let (a, b) = (t.doc.rope.byte_to_char(a), t.doc.rope.byte_to_char(b));
        t.doc.set_cursor(a, false);
        t.doc.set_cursor(b, true);
        h.frame(Vec::new());
        h.frame(Vec::new());
    }

    fn selected(h: &mut Harness) -> String {
        let t = h.app.editor().unwrap();
        let s = t.doc.primary();
        t.doc.rope.slice(s.start()..s.end()).to_string()
    }

    fn name_dialog(h: &Harness) -> Option<(Kind, egui::Pos2)> {
        match &h.app.overlay {
            Overlay::Refactor(d) => match &**d {
                Dialog::Name { kind, .. } => Some((*kind, h.ctx.memory(|m| m.area_rect(egui::Id::unique(("tenet-refactor-near", "refactor-name")))).map_or(egui::Pos2::ZERO, |r| r.min))),
                _ => None,
            },
            _ => None,
        }
    }

    /// Alt-Entrée puis « Extraire une méthode… », à la souris puis au clavier : la fenêtre de nom
    /// est ouverte à l'image suivante, et le reste ; près du curseur ; la sélection partielle est
    /// élargie aux deux instructions.
    #[test]
    fn extract_method_from_alt_enter_opens_the_name_dialog() {
        let dir = std::env::temp_dir().join(format!("tenet-refactor-ui-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("clients.php");
        std::fs::write(&file, SRC).unwrap();
        let mut h = Harness::new(&dir, Some(&file));
        h.open(&file);
        h.settle(Duration::from_secs(5));
        for mouse in [true, false] {
            // Du premier caractère de la ligne au milieu de l'instruction suivante.
            select(&mut h, "$x = $a", "$y = $x");
            h.cmd(Cmd::ShowIntentions);
            let (items, at) = match &h.app.overlay {
                Overlay::Intentions { items, at, .. } => (items.iter().map(|i| i.title).collect::<Vec<_>>(), *at),
                _ => panic!("pas de menu d'Alt-Entrée"),
            };
            let i = items.iter().position(|t| *t == "Extraire une méthode…").unwrap_or_else(|| panic!("pas d'extraction de méthode : {items:?}"));
            if mouse {
                let screen = h.ctx.content_rect();
                let x = at.x.min(screen.right() - 380.0).max(screen.left() + 4.0) + 60.0;
                let y = at.y + 2.0 + 1.0 + 4.0 + 26.0 * i as f32 + 13.0;
                h.click(egui::pos2(x, y));
            } else {
                h.keys(Key::ArrowDown, Modifiers::NONE, i);
                h.key(Key::Enter, Modifiers::NONE);
            }
            for _ in 0..3 {
                h.frame(Vec::new());
            }
            let (kind, pos) = name_dialog(&h).unwrap_or_else(|| panic!("pas de fenêtre de nom (souris : {mouse}) ; message : {:?}", h.app.message));
            assert_eq!(kind, Kind::Method);
            assert_eq!(selected(&mut h), "$x = $a + 1;\n        $y = $x * 2;");
            let caret = h.app.editor().unwrap().view.caret_screen;
            assert!((pos.y - caret.y).abs() < 60.0 && pos.y > 0.0, "fenêtre loin du curseur : {pos:?} / {caret:?}");
            h.key(Key::Escape, Modifiers::NONE);
            assert!(matches!(h.app.overlay, Overlay::None));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Un refus s'affiche en bulle, qui disparaît à la frappe.
    #[test]
    fn refusal_shows_a_bubble_until_a_key() {
        let dir = std::env::temp_dir().join(format!("tenet-refactor-refusal-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("a.php");
        std::fs::write(&file, SRC).unwrap();
        let mut h = Harness::new(&dir, Some(&file));
        h.open(&file);
        h.settle(Duration::from_secs(5));
        let t = h.app.editor().unwrap();
        t.doc.set_cursor(0, false);
        h.frame(Vec::new());
        h.cmd(Cmd::ExtractMethod);
        assert!(h.app.refusal.is_some(), "pas de bulle");
        h.frame(Vec::new());
        assert!(h.app.refusal.is_some(), "bulle fermée trop tôt");
        h.key(Key::ArrowRight, Modifiers::NONE);
        assert!(h.app.refusal.is_none(), "bulle restée après la frappe");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
