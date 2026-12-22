//! Le guide interactif (Maj-F1) : on cherche une fonction en langage courant (« changer la police »,
//! « annuler un commit »), puis le guide montre, pas à pas, où cliquer dans l'interface même :
//! l'élément à cliquer est entouré, une carte explique l'étape, ◀ et ▶ reculent et avancent.
//!
//! - Chaque commande a son guide, construit d'après le menu principal (menu › sous-menu ›
//!   commande) ou, à défaut, la palette. Quelques guides écrits à la main couvrent ce qui ne passe
//!   pas par une commande (une clé des réglages, une icône du pied de page).
//! - Les éléments de l'interface se signalent par [`anchor`] (un nom et leur rectangle), seulement
//!   pendant qu'un guide tourne : sinon, rien n'est enregistré.
//! - Le guide avance tout seul quand l'élément de l'étape suivante apparaît (le menu s'ouvre, le
//!   sous-menu se déroule), et quand la commande visée s'exécute.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

use egui::{Id, LayerId, Order, Rect, RichText, Stroke, StrokeKind, pos2, vec2};

use crate::commands::{self, Cmd};
use crate::i18n::{t, tr};
use crate::theme;

// ------------------------------------------------------------------ ancres

static ACTIVE: AtomicBool = AtomicBool::new(false);

thread_local! {
    static ANCHORS: RefCell<HashMap<String, (Rect, u64)>> = RefCell::new(HashMap::new());
}

/// Un guide tourne-t-il ? (Les ancres ne coûtent rien sinon.)
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// L'élément `name` est dessiné dans `rect` pendant cette image.
pub fn anchor(ctx: &egui::Context, name: impl FnOnce() -> String, rect: Rect) {
    if !active() {
        return;
    }
    let frame = ctx.cumulative_frame_nr();
    ANCHORS.with(|a| {
        a.borrow_mut().insert(name(), (rect, frame));
    });
}

/// L'ancre d'une commande du menu.
pub fn cmd_anchor(ctx: &egui::Context, cmd: Cmd, rect: Rect) {
    anchor(ctx, || cmd_key(cmd), rect);
}

fn cmd_key(cmd: Cmd) -> String {
    format!("cmd:{}", commands::entry(cmd).id)
}

/// Le rectangle de `name`, s'il a été dessiné à cette image ou à la précédente.
fn find(ctx: &egui::Context, name: &str) -> Option<Rect> {
    let frame = ctx.cumulative_frame_nr();
    ANCHORS.with(|a| a.borrow().get(name).filter(|(_, f)| *f + 1 >= frame).map(|(r, _)| *r))
}

// ------------------------------------------------------------------ guides

#[derive(Clone, Debug)]
pub struct Step {
    pub text: String,
    /// L'élément à entourer (une ancre), s'il y en a un.
    pub target: Option<String>,
}

fn step(text: impl Into<String>, target: Option<&str>) -> Step {
    Step { text: text.into(), target: target.map(str::to_owned) }
}

#[derive(Clone, Debug)]
pub struct Guide {
    pub title: String,
    /// Le chemin, affiché sous le titre dans la recherche (« Menu › Code › … »).
    pub detail: String,
    /// La commande que le guide mène à exécuter (« Fais-le pour moi »).
    pub cmd: Option<Cmd>,
    pub steps: Vec<Step>,
    /// Mots en plus pour la recherche (français et anglais).
    keywords: String,
}

pub const MENU_ANCHOR: &str = "ui:menu";
pub const SEARCH_ANCHOR: &str = "ui:search";

fn submenu_key(title: &str) -> String {
    format!("menu:{title}")
}

/// Ce qu'il faut avant de lancer la commande (curseur, sélection, dépôt git…).
fn prerequisite(cmd: Cmd) -> Option<&'static str> {
    use Cmd::*;
    Some(match cmd {
        ExtractVariable | ExtractConstant | ExtractMethod | SurroundWith | AiFixSelection | AiExplain => "Avant : dans l'éditeur, sélectionnez le code concerné.",
        Rename | FindUsages | PeekDefinition | PeekUsages | GotoDeclaration | GotoImplementation | GotoSuper | GotoTypeDeclaration | TypeHierarchy | CallHierarchy | InlineVariable | InlineMethod | SafeDelete | ChangeSignature | QuickDoc | ParameterInfo | ImportClass => {
            "Avant : dans l'éditeur, placez le curseur sur le nom concerné."
        }
        Duplicate | DeleteLine | ToggleComment | MoveLineUp | MoveLineDown | JoinLines | ToggleCase | ToggleNameStyle | StringManipulation | NextOccurrence | AllOccurrences | CursorAbove | CursorBelow | ExpandSelection | ShrinkSelection | Fold | Unfold | Reformat => {
            "Avant : placez le curseur dans l'éditeur (ou sélectionnez les lignes)."
        }
        GitCommit | GitPush | GitPull | GitLog | GitOperations | DiffHead | FileHistory | ToggleBlame | ShowChanges => "Le projet doit être un dépôt git.",
        DeployUploadChanged | DeployUploadFile | DeployDownloadFile | DeployCompare | DeployMenu => "Il faut d'abord un déploiement (Outils › Déploiements…).",
        RunTestsFile => "Avant : ouvrez le fichier de tests.",
        HttpRun => "Avant : ouvrez un fichier .http et placez le curseur dans la requête.",
        MoveClass => "Avant : placez le curseur dans la classe à déplacer.",
        PullMembersUp | PushMembersDown | ExtractInterface => "Avant : placez le curseur dans la classe (PHP).",
        _ => return None,
    })
}

/// Les étapes qui mènent à une commande par les menus, et le chemin affiché : le menu principal
/// (☰), ou sous macOS la barre des menus du système (rien à y entourer : le guide avance quand la
/// commande s'exécute, ou avec ▶). None si aucun menu ne la propose.
fn menu_steps(cmd: Cmd) -> Option<(Vec<Step>, String)> {
    let label = commands::entry(cmd).label();
    if cfg!(target_os = "macos") {
        let menu = if commands::MAC_APP_MENU.contains(&cmd) { "Tenet" } else { t(commands::mac_menu_of(cmd)?) };
        // Le menu de l'application nomme ces commandes à la manière de macOS.
        let label = match cmd {
            Cmd::About => t("À propos de Tenet"),
            Cmd::Settings => t("Réglages…"),
            Cmd::Quit => t("Quitter Tenet"),
            _ => label,
        };
        let steps = vec![step(tr!("Dans la barre des menus, en haut de l'écran, ouvrez le menu « {} ».", menu), None), step(tr!("Choisissez « {} ».", label), None)];
        return Some((steps, format!("{menu} › {label}")));
    }
    if commands::MAIN_TOP.contains(&cmd) {
        let steps = vec![step(t("Ouvrez le menu principal, en haut à gauche."), Some(MENU_ANCHOR)), step(tr!("Cliquez sur « {} ».", label), Some(&cmd_key(cmd)))];
        return Some((steps, format!("{} › {}", t("Menu"), label)));
    }
    let menu = commands::main_submenu(cmd)?;
    let steps = vec![
        step(t("Ouvrez le menu principal, en haut à gauche."), Some(MENU_ANCHOR)),
        step(tr!("Survolez « {} ».", t(menu)), Some(&submenu_key(menu))),
        step(tr!("Cliquez sur « {} ».", label), Some(&cmd_key(cmd))),
    ];
    Some((steps, format!("{} › {} › {}", t("Menu"), t(menu), label)))
}

/// Le guide d'une commande : par les menus, sinon par la palette.
fn command_guide(cmd: Cmd) -> Guide {
    let e = commands::entry(cmd);
    let label = e.label();
    let mut steps = Vec::new();
    if let Some(p) = prerequisite(cmd) {
        steps.push(step(t(p), None));
    }
    let detail;
    if let Some((menu, path)) = menu_steps(cmd) {
        steps.extend(menu);
        detail = path;
    } else {
        steps.push(step(t("Cliquez dans la recherche en haut à droite (ou Ctrl-P) : c'est la palette de commandes."), Some(SEARCH_ANCHOR)));
        steps.push(step(tr!("Tapez « {} », puis Entrée.", label), None));
        detail = format!("{} › {}", t("Palette"), label);
    }
    let keys = e.keys();
    if !keys.is_empty() {
        steps.push(step(tr!("C'est fait. La prochaine fois, le raccourci suffit : {}", crate::i18n::shortcut(keys)), None));
    } else {
        steps.push(step(t("C'est fait."), None));
    }
    Guide { title: label.to_string(), detail, cmd: Some(cmd), steps, keywords: format!("{} {} {}", e.fr, e.id.replace('_', " "), commands::keywords(cmd)) }
}

/// Les guides écrits à la main : ce qui ne passe pas par une seule commande.
fn written_guides() -> Vec<Guide> {
    let settings_steps = |key: &str, value_hint: &str| -> Vec<Step> {
        let mut steps = menu_steps(Cmd::Settings).map(|(s, _)| s).unwrap_or_default();
        steps.extend([
            step(t("Les réglages s'ouvrent dans un onglet. Cliquez sur « Ajouter une clé »."), Some("settings:add")),
            step(tr!("Choisissez « {} » dans la liste.", key), Some(&format!("settings:key:{key}"))),
            step(tr!("Remplacez la valeur : {}. Enregistrez (Ctrl-S) : c'est appliqué tout de suite.", value_hint), None),
        ]);
        steps
    };
    let (tools_steps, tools_detail) = menu_steps(Cmd::Tools).unwrap_or_default();
    vec![
        Guide {
            title: t("Changer la police de l'interface").into(),
            detail: format!("{} › ui_font", t("Réglages")),
            cmd: None,
            steps: settings_steps("ui_font", t("le nom d'une police installée entre guillemets droits, par exemple Inter")),
            keywords: "police fonte font typo typographie caractères interface menus ui_font lisible illisible".into(),
        },
        Guide {
            title: t("Changer la taille du texte de l'interface").into(),
            detail: format!("{} › ui_font_size", t("Réglages")),
            cmd: None,
            steps: settings_steps("ui_font_size", t("une taille en points, par exemple 15")),
            keywords: "taille police texte interface menus agrandir grossir petit gros size ui_font_size".into(),
        },
        Guide {
            title: t("Changer la police du code").into(),
            detail: format!("{} › code_font", t("Réglages")),
            cmd: None,
            steps: settings_steps("code_font", t("le nom d'une police à chasse fixe entre guillemets droits, par exemple JetBrains Mono")),
            keywords: "police fonte font code éditeur monospace chasse fixe code_font".into(),
        },
        Guide {
            title: t("Installer un outil externe (ruff, oxlint, Inter, llama-server…)").into(),
            detail: tools_detail,
            cmd: Some(Cmd::Tools),
            steps: tools_steps.into_iter().chain([step(t("Dans la fenêtre, cliquez sur « Installer » à droite de l'outil voulu. Tenet le télécharge et le vérifie."), Some("tools:window"))]).collect(),
            keywords: "installer télécharger outil paquet dépendance linter oxlint ruff ty node npm police inter emoji modèle llama install download".into(),
        },
        Guide {
            title: t("Voir les fichiers modifiés (git)").into(),
            detail: t("Panneau de gauche › onglet Git").into(),
            cmd: Some(Cmd::ShowChanges),
            steps: vec![
                step(t("Cliquez sur l'onglet Git, en haut du panneau de gauche. Point orange : il y a des modifications."), Some("side:changes")),
                step(t("Le panneau de gauche liste les fichiers modifiés ; un clic ouvre la comparaison."), None),
            ],
            keywords: "git modifications changements changes diff status modifiés".into(),
        },
        Guide {
            title: t("Afficher la structure du fichier").into(),
            detail: t("Affichage › Structure du fichier").into(),
            cmd: Some(Cmd::ShowStructure),
            steps: vec![
                step(t("Menu Affichage › Structure du fichier (Alt-7)."), None),
                step(t("Les classes et méthodes du fichier s'affichent à gauche ; un clic y mène."), None),
            ],
            keywords: "structure plan outline méthodes fonctions classes".into(),
        },
        Guide {
            title: t("Ouvrir une base de données").into(),
            detail: t("Pied de page › icône base de données").into(),
            cmd: Some(Cmd::Databases),
            steps: vec![
                step(t("Cliquez sur l'icône de base de données, en bas à gauche."), Some("side:db")),
                step(t("Ajoutez une connexion (MySQL, PostgreSQL, SQLite…) puis ouvrez ses tables."), None),
            ],
            keywords: "base données database sql mysql postgres postgresql sqlite bdd table requête connexion".into(),
        },
        Guide {
            title: t("Voir une image ou le contenu d'un zip").into(),
            detail: t("Explorateur › double-clic").into(),
            cmd: None,
            steps: vec![
                step(t("Dans l'explorateur, à gauche, double-cliquez sur l'image ou l'archive."), Some("side:project")),
                step(t("Image : molette pour zoomer, glisser pour déplacer, double-clic pour 100 %. Zip : la liste des fichiers, avec un filtre."), None),
            ],
            keywords: "image photo png jpg zip archive jar aperçu voir visionneuse viewer binaire".into(),
        },
    ]
}

/// Tous les guides : les écrits à la main, puis un par commande.
pub fn all() -> Vec<Guide> {
    let mut v = written_guides();
    v.extend(commands::ENTRIES.iter().filter(|e| e.cmd != Cmd::Guide).map(|e| command_guide(e.cmd)));
    v
}

// ------------------------------------------------------------------ recherche

/// Minuscules, sans accents.
fn fold(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'à' | 'â' | 'ä' | 'á' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'î' | 'ï' | 'í' => 'i',
            'ô' | 'ö' | 'ó' => 'o',
            'ù' | 'û' | 'ü' | 'ú' => 'u',
            'ç' => 'c',
            'ñ' => 'n',
            c => c,
        })
        .collect()
}

fn words(s: &str) -> Vec<String> {
    fold(s).split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_owned).collect()
}

/// Les mots qui ne disent rien de la fonction cherchée.
const STOP: &[&str] = &[
    "comment", "faire", "fait", "je", "j", "veux", "voudrais", "peux", "peut", "on", "le", "la", "les", "l", "un", "une", "des", "de", "du", "d", "a", "au", "aux", "en", "dans", "sur", "pour", "par", "avec", "mon", "ma", "mes", "ce", "cet", "cette", "ces", "qui", "que", "quoi",
    "ou", "et", "est", "il", "y", "how", "do", "i", "to", "the", "an", "of", "in", "on", "my", "can", "with", "for", "is", "what", "where", "como", "el", "los", "las", "una", "por", "para", "con", "mi", "se", "puedo",
];

/// Des mots qui veulent dire la même chose (français, anglais, espagnol).
const SYNONYMS: &[&[&str]] = &[
    &["police", "fonte", "font", "typo", "fuente"],
    &["taille", "size", "grossir", "agrandir", "zoom", "tamano"],
    &["chercher", "rechercher", "trouver", "find", "search", "buscar"],
    &["remplacer", "replace", "reemplazar"],
    &["supprimer", "effacer", "delete", "remove", "borrar", "eliminar"],
    &["renommer", "rename", "renombrar"],
    &["fichier", "file", "archivo"],
    &["dossier", "repertoire", "folder", "directory", "carpeta"],
    &["comparer", "diff", "compare", "difference", "differences", "comparar"],
    &["installer", "telecharger", "install", "download", "instalar", "descargar"],
    &["terminal", "console", "shell"],
    &["base", "database", "bdd", "sql", "datos"],
    &["deployer", "deploiement", "deploy", "ftp", "sftp", "serveur", "server", "upload", "envoyer", "desplegar"],
    &["historique", "history", "historial"],
    &["raccourci", "raccourcis", "shortcut", "shortcuts", "keymap", "touche", "touches", "atajo"],
    &["reglage", "reglages", "settings", "preferences", "parametres", "configuration", "config", "options", "ajustes"],
    &["methode", "fonction", "method", "function", "funcion", "metodo"],
    &["aller", "goto", "naviguer", "sauter", "jump", "ir"],
    &["annuler", "undo", "deshacer"],
    &["valider", "commit", "commiter", "commite"],
    &["pousser", "push", "envoyer"],
    &["tirer", "pull", "recuperer", "mettre"],
    &["ia", "ai", "claude", "gemini", "llm", "intelligence"],
    &["test", "tests", "phpunit", "pytest", "jest", "unitaires", "pruebas"],
    &["plier", "replier", "fold", "plegar"],
    &["deplier", "unfold", "desplegar"],
    &["dupliquer", "duplicate", "duplicar"],
    &["commentaire", "commenter", "comment", "comentar"],
    &["ligne", "lignes", "line", "lines", "linea"],
    &["onglet", "onglets", "tab", "tabs", "pestana"],
    &["projet", "project", "proyecto"],
    &["ouvrir", "open", "abrir"],
    &["enregistrer", "sauvegarder", "sauver", "save", "guardar"],
    &["formater", "reformater", "format", "reformat", "indenter", "formatear"],
    &["erreur", "erreurs", "probleme", "problemes", "error", "errors", "problem", "problems", "warning"],
    &["image", "photo", "picture", "imagen"],
    &["branche", "branch", "rama"],
    &["signet", "signets", "bookmark", "bookmarks", "marcador"],
];

fn expand(word: &str) -> Vec<String> {
    let mut out = vec![word.to_string()];
    for group in SYNONYMS {
        if group.iter().any(|g| *g == word || word.len() >= 5 && g.starts_with(word)) {
            out.extend(group.iter().map(|g| g.to_string()));
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Une faute de frappe au plus (mots de 5 lettres et plus).
fn near(a: &str, b: &str) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if a.len() < 5 || b.len() < 5 || a.len().abs_diff(b.len()) > 1 {
        return false;
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + usize::from(a[i - 1] != b[j - 1]));
        }
        prev = cur;
    }
    prev[b.len()] <= 1
}

/// La force du lien entre un mot de la requête (et ses synonymes) et les mots d'un guide.
fn word_score(variants: &[String], doc: &[String]) -> u32 {
    let mut best = 0;
    for v in variants {
        for d in doc {
            let s = if d == v {
                4
            } else if v.len() >= 3 && d.starts_with(v.as_str()) {
                3
            } else if d.len() >= 4 && v.starts_with(d.as_str()) {
                2
            } else if near(v, d) {
                1
            } else {
                0
            };
            best = best.max(s);
        }
    }
    best
}

/// Les guides qui répondent à `query`, les meilleurs d'abord. Requête vide : tous, dans l'ordre.
pub fn search(guides: &[Guide], query: &str) -> Vec<usize> {
    let q: Vec<String> = words(query).into_iter().filter(|w| !STOP.contains(&w.as_str())).collect();
    if q.is_empty() {
        return (0..guides.len()).collect();
    }
    let variants: Vec<Vec<String>> = q.iter().map(|w| expand(w)).collect();
    let mut scored: Vec<(u32, usize)> = guides
        .iter()
        .enumerate()
        .filter_map(|(i, g)| {
            let title = words(&g.title);
            let rest = words(&format!("{} {}", g.detail, g.keywords));
            let mut total = 0;
            let mut matched = 0;
            for v in &variants {
                let s = (word_score(v, &title) * 2).max(word_score(v, &rest));
                if s > 0 {
                    matched += 1;
                }
                total += s;
            }
            // La moitié des mots au moins doit trouver un écho ; plus il y en a, mieux c'est.
            (matched * 2 >= variants.len() && total > 0).then_some((matched as u32 * 100 + total * 10, i))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, i)| i).collect()
}

// ------------------------------------------------------------------ déroulé

/// Ce que l'application doit faire pour le guide.
pub enum Request {
    Run(Cmd),
    /// Ouvrir la palette, ce texte déjà tapé.
    Palette(String),
}

pub struct Runner {
    guide: Guide,
    step: usize,
    /// L'élément de l'étape suivante était-il visible à l'image précédente ?
    next_was_visible: bool,
    /// Quand l'étape a commencé : l'anneau pulse un instant.
    since: f64,
}

impl Runner {
    pub fn new(guide: Guide) -> Self {
        ACTIVE.store(true, Ordering::Relaxed);
        Self { guide, step: 0, next_was_visible: false, since: 0.0 }
    }

    /// Une commande vient de s'exécuter : si c'est celle de l'étape, on passe à la suite.
    pub fn on_command(&mut self, cmd: Cmd) {
        let key = cmd_key(cmd);
        if let Some(i) = self.guide.steps.iter().position(|s| s.target.as_deref() == Some(key.as_str()))
            && i >= self.step
        {
            self.go(i + 1);
        } else if self.guide.cmd == Some(cmd) {
            self.go(self.guide.steps.len() - 1);
        }
    }

    fn go(&mut self, step: usize) {
        self.step = step.min(self.guide.steps.len() - 1);
        self.since = 0.0;
        // L'élément suivant déjà visible ne fait pas sauter l'étape : il faut qu'il apparaisse.
        self.next_was_visible = true;
    }

    /// Dessine l'anneau et la carte. `false` : le guide est fermé.
    pub fn show(&mut self, ctx: &egui::Context, requests: &mut Vec<Request>) -> bool {
        let now = ctx.input(|i| i.time);
        if self.since == 0.0 {
            self.since = now;
        }
        // Avance toute seule quand l'élément de l'étape suivante apparaît.
        let next_target = self.guide.steps.get(self.step + 1).and_then(|s| s.target.clone());
        let next_visible = next_target.as_deref().is_some_and(|n| find(ctx, n).is_some());
        if next_visible && !self.next_was_visible {
            self.go(self.step + 1);
        } else {
            self.next_was_visible = next_visible;
        }

        let screen = ctx.content_rect();
        let current = &self.guide.steps[self.step];
        let target = current.target.as_deref().and_then(|n| find(ctx, n));
        if let Some(r) = target {
            let painter = ctx.layer_painter(LayerId::new(Order::Tooltip, Id::unique("guide-ring")));
            let age = (now - self.since) as f32;
            // Une pulsation à l'arrivée sur l'étape, puis un anneau fixe.
            let pulse = if age < 1.6 { ((age * 5.0).sin() * 0.5 + 0.5) * (1.0 - age / 1.6) } else { 0.0 };
            let ring = r.expand(3.0 + pulse * 4.0);
            for (w, a) in [(10.0, 0.10), (6.0, 0.18)] {
                painter.rect_stroke(ring, 8.0, Stroke::new(w, theme::ACCENT.gamma_multiply(a)), StrokeKind::Outside);
            }
            painter.rect_stroke(ring, 8.0, Stroke::new(2.0, theme::ACCENT_TEXT), StrokeKind::Outside);
            if age < 1.6 {
                ctx.request_repaint();
            }
        }

        // La carte : à droite de l'élément s'il y a la place, sinon à gauche, sinon dessous ;
        // sans élément, en bas au centre.
        let card_w = 360.0;
        let card_h = 170.0;
        let pos = match target {
            Some(r) if r.max.x + 16.0 + card_w < screen.max.x => pos2(r.max.x + 16.0, r.min.y.clamp(screen.min.y + 8.0, screen.max.y - card_h)),
            Some(r) if r.min.x - 16.0 - card_w > screen.min.x => pos2(r.min.x - 16.0 - card_w, r.min.y.clamp(screen.min.y + 8.0, screen.max.y - card_h)),
            Some(r) => pos2(r.min.x.clamp(screen.min.x + 8.0, screen.max.x - card_w - 8.0), (r.max.y + 14.0).min(screen.max.y - card_h)),
            None => pos2(screen.center().x - card_w / 2.0, screen.max.y - card_h - 60.0),
        };
        let mut open = true;
        let mut goto: Option<usize> = None;
        let n = self.guide.steps.len();
        let last = self.step + 1 == n;
        egui::Area::new(Id::unique("guide-card")).order(Order::Tooltip).fixed_pos(pos).show(ctx, |ui| {
            crate::widgets::menu_frame().show(ui, |ui| {
                ui.set_width(card_w - 24.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(t("Guide")).size(11.5).color(theme::ACCENT_TEXT));
                    ui.label(RichText::new(&self.guide.title).size(11.5).color(theme::MUTED));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(egui::Button::new(RichText::new("✕").size(12.0)).frame(false)).on_hover_text(t("Fermer le guide (Échap)")).clicked() {
                            open = false;
                        }
                        ui.label(RichText::new(format!("{} / {}", self.step + 1, n)).size(11.5).color(theme::FAINT));
                    });
                });
                ui.add_space(4.0);
                ui.label(RichText::new(&current.text).size(14.0).color(theme::TEXT));
                if current.target.is_some() && target.is_none() {
                    ui.add_space(2.0);
                    ui.label(RichText::new(t("(L'élément n'est pas visible : revenez à l'étape précédente ou ouvrez-le.)")).size(11.5).color(theme::FAINT));
                }
                ui.add_space(8.0);
                // Les points d'avancement.
                let (dots, _) = ui.allocate_exact_size(vec2(ui.available_width(), 8.0), egui::Sense::hover());
                for i in 0..n {
                    let c = pos2(dots.min.x + 4.0 + i as f32 * 14.0, dots.center().y);
                    let color = if i == self.step { theme::ACCENT_TEXT } else if i < self.step { theme::MUTED } else { theme::BORDER_STRONG };
                    ui.painter().circle_filled(c, if i == self.step { 3.5 } else { 2.5 }, color);
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.add_enabled(self.step > 0, egui::Button::new(t("◀ Précédent"))).clicked() {
                        goto = Some(self.step - 1);
                    }
                    if last {
                        if ui.button(t("Terminer")).clicked() {
                            open = false;
                        }
                    } else if ui.button(t("Suivant ▶")).clicked() {
                        goto = Some(self.step + 1);
                    }
                    if !last && let Some(cmd) = self.guide.cmd {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let palette = self.guide.detail.starts_with(t("Palette"));
                            if ui.button(t("Fais-le pour moi")).on_hover_text(t("Lance la commande directement")).clicked() {
                                if palette {
                                    requests.push(Request::Palette(commands::entry(cmd).label().to_string()));
                                } else {
                                    requests.push(Request::Run(cmd));
                                }
                            }
                        });
                    }
                });
            });
        });
        if let Some(i) = goto {
            self.go(i);
        }
        // Échap ferme le guide, sauf s'il ferme d'abord un menu.
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) && !egui::Popup::is_any_open(ctx) {
            open = false;
        }
        if !open {
            close();
        }
        open
    }
}

/// Le guide est fermé : les ancres ne sont plus relevées.
pub fn close() {
    ACTIVE.store(false, Ordering::Relaxed);
    ANCHORS.with(|a| a.borrow_mut().clear());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn titles(q: &str) -> Vec<String> {
        let g = all();
        search(&g, q).into_iter().take(3).map(|i| g[i].title.clone()).collect()
    }

    #[test]
    fn natural_questions_find_their_guide() {
        // Les titres sont traduits : un autre test ne doit pas changer la langue entre-temps.
        let _lock = crate::i18n::TEST_LANG.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(titles("comment changer la police des menus")[0], "Changer la police de l'interface");
        assert_eq!(titles("how to rename a variable")[0], "Renommer…");
        assert!(titles("installer oxlint").contains(&"Installer un outil externe (ruff, oxlint, Inter, llama-server…)".to_string()));
        assert!(titles("extraire methode").contains(&"Extraire une méthode…".to_string()));
        // Une faute de frappe passe.
        assert!(titles("renomer").contains(&"Renommer…".to_string()));
    }

    #[test]
    fn every_command_guide_ends_on_its_command_or_palette() {
        for e in commands::ENTRIES.iter().filter(|e| e.cmd != Cmd::Guide) {
            let g = command_guide(e.cmd);
            assert!(g.steps.len() >= 2, "{}", e.id);
            let key = cmd_key(e.cmd);
            // Sous macOS, la barre des menus est celle du système : rien à désigner dans la fenêtre.
            let native = cfg!(target_os = "macos") && menu_steps(e.cmd).is_some();
            let reaches = native || g.steps.iter().any(|s| s.target.as_deref() == Some(key.as_str())) || g.detail.starts_with(t("Palette"));
            assert!(reaches, "{}", e.id);
        }
    }

    #[test]
    fn a_command_moves_the_guide_on() {
        let mut r = Runner::new(command_guide(Cmd::ExtractMethod));
        r.on_command(Cmd::ExtractMethod);
        assert_eq!(r.step, r.guide.steps.len() - 1);
        close();
    }
}
