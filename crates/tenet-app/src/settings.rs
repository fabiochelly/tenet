//! Réglages : un seul fichier JSON, ~/.config/tenet/settings.json, créé avec les valeurs par
//! défaut au premier lancement. Une clé absente prend sa valeur par défaut. Le fichier s'ouvre
//! dans un onglet (Outils › Réglages) et s'applique dès qu'il est enregistré.

use crate::i18n::tr;
use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Langue de l'interface : « auto » (celle du système), « fr », « en » ou « es ».
    pub language: String,
    /// Police de code (famille fontconfig) ; à défaut, la première de MonoLisa, JetBrains Mono…
    pub code_font: Option<String>,
    /// Police de l'interface (menus, onglets, panneaux) : un nom de famille installée. À
    /// défaut, celle du système : San Francisco sur macOS, Segoe UI sur Windows, Inter sur Linux.
    pub ui_font: Option<String>,
    /// Taille de la police de code, en points (Ctrl-molette la change le temps de la session).
    pub code_font_size: f32,
    /// Taille de la police de l'interface, en points.
    pub ui_font_size: f32,
    /// Taille de la police du terminal, en points ; à défaut, celle du code.
    pub terminal_font_size: Option<f32>,
    /// Hauteur de ligne de l'éditeur, en multiple de la taille de police.
    pub line_height: f32,
    /// Fine ligne entre les méthodes, comme IntelliJ.
    pub method_separators: bool,
    /// Rainbow brackets : parenthèses, crochets et accolades colorés selon leur profondeur (quatre couleurs du thème, en cycle), pour voir d'un coup d'œil quel signe ferme lequel. Ni ceux des chaînes ni ceux des commentaires.
    pub rainbow_brackets: bool,
    /// Retour à la ligne automatique : extensions des fichiers dont les longues lignes se
    /// coupent au bord de la fenêtre dès l'ouverture (ex. : ["md", "txt"]). Pour un onglet,
    /// Affichage › Retour à la ligne automatique l'active ou le désactive.
    pub soft_wrap: Vec<String>,
    /// Défilement amorti (molette, touches, sauts) ; le pavé tactile reste direct.
    pub smooth_scroll: bool,
    /// Lignes par cran de molette.
    pub wheel_lines: f32,
    /// Pavé tactile : multiplicateur de vitesse, et élan au lâcher.
    pub trackpad_speed: f32,
    pub trackpad_inertia: bool,
    /// Défilement collant : les lignes d'en-tête des blocs englobants (classe, méthode, if,
    /// foreach, fonction anonyme…) restent figées en haut de l'éditeur quand elles en sortent ;
    /// un clic y mène.
    pub sticky_scroll: bool,
    /// Nombre maximal de lignes figées par le défilement collant.
    pub sticky_scroll_max_lines: usize,
    /// Minimap à droite de l'éditeur, comme Sublime Text : le fichier en miniature, la zone
    /// visible surlignée (clic et glisser pour s'y déplacer).
    pub minimap: bool,
    /// Largeur de la minimap, en points.
    pub minimap_width: u32,
    /// Apparence de la minimap : « blocks » (un bloc par caractère, les mots d'un seul tenant)
    /// ou « characters » (un pavé par caractère, plus grand).
    pub minimap_render: String,
    /// Aide aux paramètres pendant la saisie d'un appel, et documentation au survol.
    pub parameter_hints: bool,
    pub hover_docs: bool,
    /// Débogueur, pendant une pause : la valeur de la variable (ou de la sélection) sous la
    /// souris, en tête de l'infobulle, dépliable.
    pub debug_hover_values: bool,
    /// Un guillemet ou une parenthèse tapé sur une sélection l'encadre.
    pub surround_selection: bool,
    /// Emmet : Tab déploie l'abréviation avant le curseur (`ul>li*3`, `div.a#b`, `m10`, `df`)
    /// en HTML, en JSX et en CSS ; la liste de complétion la montre déployée.
    pub emmet: bool,
    /// Où Emmet s'applique : « html », « php » (hors de `<?php ?>`), « twig », « blade »,
    /// « vue », « jsx », « tsx », « js », « css », « scss », « sass », « less ».
    pub emmet_languages: Vec<String>,
    /// Durées de frappe et d'image dans la barre d'état (diagnostic).
    pub show_frame_time: bool,
    /// Noms des paramètres devant les valeurs littérales des appels.
    pub inlay_hints: bool,
    /// Pastilles sur les occurrences du nom sous le curseur.
    pub highlight_usages: bool,
    /// Variables inutilisées et code mort atténués, variables réaffectées soulignées.
    pub semantic_marks: bool,
    /// Requêtes SQL écrites sur plusieurs lignes : trait lumineux à leur gauche et étiquette
    /// « SQL » (avec la base qui les valide).
    pub sql_marker: bool,
    /// Multibuffer (résultats, problèmes, modifications réunis dans un onglet éditable) : lignes
    /// de contexte montrées de part et d'autre de chaque endroit.
    pub multibuffer_context_lines: usize,
    /// Multibuffer : lignes ajoutées à un extrait par ses boutons ↑ et ↓.
    pub multibuffer_expand_lines: usize,
    /// Inspections de tenet (PHP) : appels, noms inconnus, erreurs fatales, fautes de frappe.
    pub inspections: bool,
    /// Inspections désactivées partout, par code (« possibly-null-array-access »…). Pour un
    /// fichier, une fonction ou une ligne : un commentaire `@noinspection code` (Alt-Entrée).
    pub disabled_inspections: Vec<String>,
    /// Diagnostics montrés, du plus laxiste au plus sévère : « none » (aucun, sauf la syntaxe),
    /// « errors », « warnings » (erreurs et avertissements : le plus simple pour ne plus voir les
    /// faibles), « weak » (en plus, les faibles en pointillé discret, non comptés : le défaut ; ancien
    /// nom « important »), « all » (tout, jusqu'aux informations, faibles comptés).
    pub diagnostics_level: String,
    /// Seuil propre à un analyseur, par nom de source (mago, phpstan, tenet, sql, ty, ruff,
    /// oxlint…) : mêmes mots que diagnostics_level ; le plus laxiste des deux s'applique.
    pub diagnostics_level_by_source: BTreeMap<String, String>,
    /// Gravité de chaque inspection, par code : « error », « warning », « weak », « info » ou
    /// « off ». Le plus simple : le formulaire à droite de settings.json, où on la choisit en
    /// cochant. Par projet : le même objet dans `.tenet/inspections.json`.
    pub inspection_levels: BTreeMap<String, String>,
    /// Nombre d'usages en fin de ligne des classes, fonctions et méthodes (clic : les usages).
    pub usage_counts: bool,
    /// Erreurs PHP réellement survenues, lues dans le journal du projet (fichier `error_log`,
    /// `php_errors.log`… ou journaux des conteneurs Docker du projet) et montrées sur leur
    /// ligne, avec une marque dans la marge.
    pub runtime_errors: bool,
    /// Le journal d'erreurs PHP à suivre (chemin absolu ou relatif au projet) ; vide : cherché
    /// dans le projet, puis dans les conteneurs Docker du projet.
    pub runtime_log: String,
    /// Failles connues des paquets installés (composer.lock) : les noms des paquets, et eux
    /// seuls, sont confrontés une fois par jour aux avis de sécurité publics de Packagist ; les
    /// paquets touchés sont signalés sur leur ligne de composer.json et composer.lock.
    pub dependency_advisories: bool,
    /// Aperçu des changements, fichier par fichier, avant d'appliquer une suppression sûre,
    /// une intégration de méthode, un déplacement de membres ou une extraction d'interface.
    pub refactor_preview: bool,
    /// Fil d'Ariane au-dessus de l'éditeur (fichier › espace de noms › classe › méthode),
    /// en PHP, Python, JavaScript et TypeScript. Désactivé par défaut.
    pub breadcrumbs: bool,
    /// Look des onglets : « neon » (lueur néon bleue au pied, par défaut), « pill » (boutons),
    /// « ember » (lueur orange au pied), « chrome » (onglet actif fondu dans l'éditeur),
    /// « segmented » (contrôle segmenté), « minimal » (texte seul, trait fondu au pied),
    /// « prism » (contour dégradé), « inset » (onglet enfoncé), « glass » (verre fumé),
    /// « ice » (verre teinté cyan), « obsidian » (verre noir, lumière d'accent).
    /// Survoler une valeur au-dessus de settings.json montre un aperçu.
    pub tab_style: String,
    /// Occurrences du nom sous le curseur : « fill », « underline », « halo », « frame », « brackets »,
    /// ou une forme et une couleur : « brackets-white » « brackets-pink » « brackets-gold »
    /// « brackets-blue » « frame-white » « frame-pink » « frame-gold » « frame-blue ».
    pub usage_style: String,
    /// Pouce de la barre de défilement : « frame » (cadre d'accent), « frame-white »
    /// (le même cadre, en blanc), « pill » (pilule fine qui s'élargit au survol), « line »
    /// (trait d'accent qui devient un pouce au survol, par défaut).
    pub scrollbar_style: String,
    /// Rayon des coins du pouce de la barre de défilement, en pixels (7 par défaut, 0 : angles droits, 11 au plus).
    pub scrollbar_radius: u32,
    /// Apparence des sélections : « classic », « soft », « outline », « glow », « violet »,
    /// « cyan », « graphite ».
    pub selection_style: String,
    /// Couleurs du code : « graphite », « tokyo », « darcula », « vscode », « catppuccin », « rosepine »,
    /// « kanagawa », « neon », « onedark », « dracula », « alabaster ». Survoler une valeur au-dessus de settings.json
    /// montre un aperçu.
    pub syntax_theme: String,
    /// Autocomplétion par l'IA (texte fantôme, Tab), jamais dans settings.json ; modèle local (llama.cpp) par
    /// défaut, voir ai_completion_provider : serveur (hôte:port, démarré par tenet s'il ne répond pas), modèle GGUF
    /// (vide : Qwen2.5-Coder 1.5B dans ~/.local/share/tenet), lignes au plus, pause de frappe avant
    /// la demande (350 ms au moins pour une IA distante).
    pub ai_completion: bool,
    pub ai_server: String,
    pub ai_model: String,
    pub ai_max_lines: usize,
    pub ai_delay_ms: u64,
    /// Qui propose l'autocomplétion : « local » (modèle sur la machine, rien n'en sort), « gemini »
    /// (clé gemini_key, modèle gemini_completion_model) ou « claude » (Claude Code et votre abonnement,
    /// sans clé ; modèle claude_completion_model). Seules quelques dizaines de lignes autour du
    /// curseur partent, jamais le fichier entier ; chaque demande compte dans le quota ou les
    /// limites de l'abonnement.
    pub ai_completion_provider: String,
    /// Modèle Gemini de l'autocomplétion (tout identifiant accepté ; tarif affiché au survol).
    /// Vide : gemini-3.1-flash-lite. Proposés : « gemini-3.1-flash-lite » « gemini-3.5-flash-lite »
    /// « gemini-2.5-flash-lite » « gemini-3-flash-preview ».
    pub gemini_completion_model: String,
    /// Modèle Claude de l'autocomplétion : « haiku » « sonnet » (ou un identifiant complet). Vide : haiku,
    /// le plus rapide.
    pub claude_completion_model: String,
    /// Qui rédige les messages de commit (plus rares, ils demandent un meilleur texte) :
    /// « local » (modèle sur la machine, rien n'en sort), « gemini » (clé gemini_key, modèle
    /// gemini_commit_model) ou « claude » (Claude Code et votre abonnement, sans clé ; modèle
    /// claude_commit_model).
    pub commit_model: String,
    /// Qui rédige les textes courants, fréquents (PHPDoc, corriger, expliquer, failles) :
    /// « local », « gemini » (modèle gemini_model) ou « claude » (modèle claude_doc_model).
    /// L'autocomplétion a son propre choix : ai_completion_provider.
    pub doc_model: String,
    /// Fichier du modèle local instruct (chemin d'un .gguf), quand commit_model ou doc_model vaut
    /// local. Vide : Marlin-4B s'il est dans ~/.local/share/tenet/models, sinon un fichier dont le
    /// nom contient instruct, sinon le modèle de l'autocomplétion (plus sommaire).
    pub local_model: String,
    /// Fichier du modèle de l'agent local (chemin d'un .gguf), pour « IA : agent local… ». Vide :
    /// le plus gros .gguf de ~/.local/share/tenet/models (Gemma 4 26B A4B QAT conseillé, 14,2 Go ; Ornith 1.5 35B, plus rapide).
    pub agent_model: String,
    /// Clé de l'API Gemini (aistudio.google.com). Vide : la variable d'environnement GEMINI_API_KEY.
    pub gemini_key: String,
    /// Modèle Gemini des textes courants (tout identifiant accepté ; tarif affiché au survol).
    /// Vide : gemini-3.1-flash-lite.
    /// Proposés : « gemini-3.1-flash-lite » « gemini-3.5-flash-lite » « gemini-2.5-flash-lite »
    /// « gemini-3-flash-preview » « gemini-3.6-flash » « gemini-3.8-flash » « gemini-4-hydrogen »
    /// « gemini-4-neon » « gemini-4-carbon » « gemini-3.1-pro-preview ».
    pub gemini_model: String,
    /// Modèle Gemini des messages de commit (tout identifiant accepté ; tarif affiché au survol).
    /// Vide : gemini-3.8-flash. Proposés : « gemini-3.8-flash » « gemini-3.6-flash »
    /// « gemini-3.5-flash-lite » « gemini-3.1-flash-lite » « gemini-4-hydrogen » « gemini-4-neon »
    /// « gemini-4-carbon » « gemini-3.1-pro-preview ».
    pub gemini_commit_model: String,
    /// Modèle Claude des messages de commit : « sonnet » « opus » « haiku » (ou un identifiant complet).
    /// Vide : sonnet.
    pub claude_commit_model: String,
    /// Modèle Claude des textes courants : « haiku » « sonnet » « opus ». Vide : haiku.
    pub claude_doc_model: String,
    /// Met en valeur la méthode où se trouve le curseur.
    pub highlight_current_method: bool,
    /// Fond de la méthode mise en valeur : « glass » (carte vitrée), « raised » (carte pleine un rien plus claire), « dark », « tint », « none ».
    pub method_background: String,
    /// Cadre arrondi de la méthode mise en valeur : « thin » (trait fin), « dotted », « none ».
    pub method_border: String,
    /// Ctrl-Maj-N et Ctrl-Maj-F cherchent aussi dans les fichiers ignorés par git.
    pub search_ignored: bool,
    /// Dossiers lourds jamais parcourus par l'index, la recherche ni Mago (dépôts, caches, sorties de compilation), par nom.
    pub search_exclude: Vec<String>,
    /// Dossiers qui ne servent que de stubs, par nom (dépendances : vendor, node_modules, .venv, site-packages…) : ni parcourus par l'index et la recherche, ni analysés ni signalés ; Mago n'y lit que les classes que le projet utilise. Un dossier retiré de la liste est analysé comme le projet.
    pub stubs_only: Vec<String>,
    /// Réappliquer une mise de côté (shelf) en retire les fichiers réappliqués, comme IntelliJ ; false : elle reste entière dans la liste.
    pub shelf_remove_applied: bool,
    /// Analyseurs actifs : mago, phpstan (PHP), ruff, ty, basedpyright (Python), oxlint (JS / TS). Les erreurs de syntaxe (tous langages)
    /// sont toujours signalées.
    pub linters: Vec<String>,
    /// Valide le HTML (html-validate, installé avec les outils, à l'enregistrement) ; les pages
    /// modèles déclarées dans `.tenet/inspections.json` (`templates`) sont lues marqueurs
    /// neutralisés.
    pub html_validate: bool,
    /// Serveurs de langage, par famille (« php », « typescript », « python », « rust ») : la
    /// commande à lancer, ou [] pour n'en utiliser aucun. Absent : le premier trouvé.
    pub lsp: BTreeMap<String, Vec<String>>,
    /// Mémoire donnée à PHPStan.
    pub phpstan_memory: String,
    /// Chemins des outils, quand ils ne sont ni dans le PATH ni dans les dossiers habituels
    /// (vendor/bin, node_modules/.bin, Mason, Zed). Ex. : { "phpstan": "/opt/phpstan.phar" }.
    pub tools: BTreeMap<String, String>,
    /// Commande des tests PHP (PHPUnit, Pest) quand ils ne tournent que dans un conteneur, par
    /// projet : clé = chemin ou nom du dossier du projet, « * » pour tous. Tenet y ajoute ses
    /// arguments (--teamcity, --filter, le fichier relatif à ce dossier) et la lance depuis le
    /// dossier de phpunit.xml ou de composer.json. Ex. : { "monprojet": "docker compose exec -T php vendor/bin/phpunit" }.
    /// Absent : vendor/bin/pest ou vendor/bin/phpunit du projet.
    pub test_command: BTreeMap<String, String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: "auto".into(),
            code_font: None,
            ui_font: None,
            code_font_size: 15.0,
            ui_font_size: 14.0,
            terminal_font_size: None,
            line_height: 1.55,
            method_separators: true,
            rainbow_brackets: false,
            soft_wrap: vec!["md".into(), "txt".into()],
            smooth_scroll: true,
            wheel_lines: 5.0,
            trackpad_speed: 2.5,
            trackpad_inertia: true,
            sticky_scroll: true,
            sticky_scroll_max_lines: 5,
            minimap: false,
            minimap_width: 100,
            minimap_render: "blocks".into(),
            parameter_hints: true,
            hover_docs: true,
            debug_hover_values: true,
            surround_selection: true,
            emmet: true,
            emmet_languages: crate::emmet::DEFAULT_LANGUAGES.iter().map(|s| s.to_string()).collect(),
            show_frame_time: false,
            inlay_hints: true,
            highlight_usages: true,
            semantic_marks: true,
            sql_marker: true,
            multibuffer_context_lines: 2,
            multibuffer_expand_lines: 5,
            inspections: true,
            disabled_inspections: Vec::new(),
            diagnostics_level: "weak".into(),
            diagnostics_level_by_source: BTreeMap::new(),
            inspection_levels: BTreeMap::new(),
            usage_counts: true,
            runtime_errors: true,
            runtime_log: String::new(),
            dependency_advisories: true,
            refactor_preview: true,
            breadcrumbs: false,
            tab_style: "neon".into(),
            usage_style: "brackets-gold".into(),
            scrollbar_style: "line".into(),
            scrollbar_radius: 7,
            selection_style: "outline".into(),
            syntax_theme: "graphite".into(),
            ai_completion: true,
            ai_server: String::new(),
            ai_model: String::new(),
            commit_model: "local".into(),
            doc_model: "local".into(),
            local_model: String::new(),
            agent_model: String::new(),
            gemini_key: String::new(),
            gemini_model: String::new(),
            gemini_commit_model: String::new(),
            claude_commit_model: String::new(),
            claude_doc_model: String::new(),
            ai_max_lines: 15,
            ai_delay_ms: 150,
            ai_completion_provider: "local".into(),
            gemini_completion_model: String::new(),
            claude_completion_model: String::new(),
            highlight_current_method: true,
            method_background: "glass".into(),
            method_border: "thin".into(),
            search_ignored: true,
            shelf_remove_applied: true,
            search_exclude: crate::deps::HEAVY_DIRS.iter().map(|d| d.to_string()).collect(),
            stubs_only: crate::deps::DEPENDENCY_DIRS.iter().map(|d| d.to_string()).collect(),
            linters: vec!["mago".into(), "phpstan".into(), "ruff".into(), "ty".into(), "oxlint".into()],
            html_validate: true,
            lsp: BTreeMap::new(),
            phpstan_memory: "2G".into(),
            tools: BTreeMap::new(),
            test_command: BTreeMap::new(),
        }
    }
}

pub fn path() -> Option<PathBuf> {
    let base = crate::platform::config_dir()?;
    Some(base.join("tenet").join("settings.json"))
}

impl Settings {
    /// Lit le fichier ; s'il n'existe pas, l'écrit avec les valeurs par défaut. Une erreur de
    /// syntaxe est renvoyée avec les réglages par défaut, pour être affichée.
    pub fn load() -> (Self, Option<String>) {
        let Some(path) = path() else {
            return (Self::default(), None);
        };
        match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str(&text) {
                Ok(s) => (s, None),
                Err(e) => (Self::default(), Some(tr!("Réglages illisibles ({}), valeurs par défaut : {}", path.display(), e))),
            },
            Err(_) => {
                let s = Self::default();
                if let Some(dir) = path.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                let _ = std::fs::write(&path, serde_json::to_string_pretty(&s).unwrap_or_default() + "\n");
                (s, None)
            }
        }
    }

    /// Retour à la ligne automatique par défaut pour ce fichier (selon son extension).
    pub fn soft_wrap_for(&self, path: &std::path::Path) -> bool {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        self.soft_wrap.iter().any(|e| e.trim_start_matches('.').eq_ignore_ascii_case(ext))
    }

    /// La commande des tests PHP du projet (réglage test_command) : son chemin, son nom, ou « * ».
    pub fn test_command(&self, root: &std::path::Path) -> Option<String> {
        let name = root.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let full = root.to_string_lossy();
        let full = full.trim_end_matches('/');
        self.test_command
            .iter()
            .find(|(k, _)| k.trim_end_matches('/') == full)
            .or_else(|| self.test_command.iter().find(|(k, _)| k.as_str() == name))
            .or_else(|| self.test_command.get_key_value("*"))
            .map(|(_, v)| v.clone())
            .filter(|v| !v.trim().is_empty())
    }

    pub fn linter(&self, name: &str) -> bool {
        if name == "html-validate" {
            return self.html_validate;
        }
        self.linters.iter().any(|l| l == name)
    }
}

/// État de l'application (pas des réglages) : projets récents, dans ~/.local/state/tenet.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub recent_projects: Vec<PathBuf>,
    /// Session de chaque projet : retrouvée à la réouverture.
    pub sessions: std::collections::BTreeMap<PathBuf, ProjectSession>,
    /// Comparaison : blocs encadrés reliés par un trait (Araxis Merge) au lieu de rubans.
    pub diff_framed: bool,
    /// Comparaison : lignes longues coupées à la largeur du volet, sauf si c'est vrai.
    pub diff_no_wrap: bool,
    /// Icône choisie par projet : chemin de l'image, ou "" pour le dossier. Absent : détectée.
    pub project_icons: std::collections::BTreeMap<PathBuf, String>,
    /// Le formulaire à droite de settings.json est replié.
    pub settings_form_hidden: bool,
    /// Dossiers favoris du dialogue « Ouvrir un projet » (colonne de gauche).
    pub folder_bookmarks: Vec<PathBuf>,
    /// Ce dialogue ne montre que les dossiers qui mènent à un dépôt git.
    pub folder_git_only: bool,
}

/// Ce qu'on retrouve en rouvrant un projet : onglets (curseur, défilement, replis), onglet
/// actif, dossiers dépliés, panneaux et leurs tailles, fichiers récents.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ProjectSession {
    pub files: Vec<FileSession>,
    pub active: Option<PathBuf>,
    pub expanded: Vec<PathBuf>,
    pub show_tree: bool,
    pub tree_width: f32,
    pub show_problems: bool,
    pub problems_height: f32,
    pub recent_files: Vec<PathBuf>,
    /// Signets : fichier, ligne, texte de la ligne (pour la retrouver si elle a bougé).
    pub bookmarks: Vec<(PathBuf, usize, String)>,
    /// Signets numérotés (Ctrl-Maj-1…9) : chiffre, fichier, ligne, texte de la ligne.
    pub numbered: Vec<(u8, PathBuf, usize, String)>,
    /// Points d'arrêt du débogueur.
    pub breakpoints: Vec<crate::debug::Breakpoint>,
    /// Expressions surveillées du débogueur.
    pub watches: Vec<String>,
    /// Points d'arrêt sur exception cochés, par adaptateur (absent : ceux par défaut).
    pub debug_exceptions: std::collections::BTreeMap<String, Vec<String>>,
    /// Dossiers exclus : absents du Ctrl-clic et de la recherche dans le projet.
    pub excluded: Vec<PathBuf>,
    /// La base qui valide les requêtes SQL : (connexion le module base de données, base).
    #[serde(default)]
    pub sql_db: Option<(String, String)>,
    /// La techno principale du projet (clé de `lsp::Family`, vue par l'index) : ses outils
    /// résidents (Mago, serveur de langage) se lancent au démarrage suivant sans attendre l'index.
    pub main: Option<String>,
    /// Explorateur : les dossiers exclus sont masqués.
    pub hide_excluded: bool,
    /// Éditeurs côte à côte : les groupes d'onglets et leur disposition (None : un seul groupe).
    pub split: Option<SplitSession>,
}

/// Les groupes d'onglets d'une zone d'édition divisée.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SplitSession {
    pub layout: SplitLayout,
    pub groups: Vec<GroupSession>,
    /// Le groupe actif.
    pub focus: usize,
}

/// La disposition : un groupe (son rang dans `groups`), ou deux parties côte à côte (`side`)
/// ou l'une sous l'autre, `ratio` étant la part de la première.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum SplitLayout {
    Group(usize),
    Split { side: bool, ratio: f32, a: Box<SplitLayout>, b: Box<SplitLayout> },
}

impl Default for SplitLayout {
    fn default() -> Self {
        SplitLayout::Group(0)
    }
}

/// Un groupe : ses fichiers dans l'ordre de sa barre, et celui qu'il affiche.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct GroupSession {
    pub files: Vec<PathBuf>,
    pub active: Option<PathBuf>,
}

impl Default for ProjectSession {
    fn default() -> Self {
        Self { files: Vec::new(), active: None, expanded: Vec::new(), show_tree: true, tree_width: 290.0, show_problems: false, problems_height: 180.0, recent_files: Vec::new(), bookmarks: Vec::new(), numbered: Vec::new(), breakpoints: Vec::new(), watches: Vec::new(), debug_exceptions: Default::default(), excluded: Vec::new(), sql_db: None, main: None, hide_excluded: false, split: None }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct FileSession {
    pub path: PathBuf,
    pub cursor: usize,
    pub scroll: f32,
    /// Premières lignes des régions repliées.
    pub folds: Vec<usize>,
    /// Retour à la ligne automatique changé pour cet onglet (absent : le réglage soft_wrap).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub soft_wrap: Option<bool>,
}

/// État à écrire par le fil d'écriture (voir `State::save`).
static STATE_PENDING: (std::sync::Mutex<Option<State>>, std::sync::Condvar) = (std::sync::Mutex::new(None), std::sync::Condvar::new());

fn state_path() -> Option<PathBuf> {
    let base = crate::platform::state_dir()?;
    Some(base.join("tenet").join("state.json"))
}

impl State {
    pub fn load() -> Self {
        state_path().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    /// Enregistre l'état sur un fil d'écriture : l'interface n'attend ni la sérialisation ni le
    /// disque. Seul le dernier état demandé est écrit. Voir `flush` pour la sortie.
    pub fn save(&self) {
        static WRITER: std::sync::Once = std::sync::Once::new();
        *STATE_PENDING.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(self.clone());
        STATE_PENDING.1.notify_one();
        WRITER.call_once(|| {
            let _ = std::thread::Builder::new().name("state-writer".into()).spawn(|| {
                loop {
                    {
                        let mut p = STATE_PENDING.0.lock().unwrap_or_else(|e| e.into_inner());
                        while p.is_none() {
                            p = STATE_PENDING.1.wait(p).unwrap_or_else(|e| e.into_inner());
                        }
                    }
                    Self::write_pending();
                }
            });
        });
    }

    /// Écrit tout de suite l'état en attente (à la sortie de l'application).
    pub fn flush() {
        Self::write_pending();
    }

    /// Prend l'état en attente et l'écrit, sous le verrou d'écriture : un état plus ancien ne peut
    /// pas être écrit après un plus récent.
    fn write_pending() {
        static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _w = WRITING.lock().unwrap_or_else(|e| e.into_inner());
        let Some(state) = STATE_PENDING.0.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
        state.write();
    }

    /// Écrit l'état d'un coup (fichier temporaire puis renommage : jamais à moitié écrit). La
    /// première écriture d'un lancement garde la version précédente dans state.json.bak.
    fn write(&self) {
        static BACKED_UP: std::sync::Once = std::sync::Once::new();
        let Some(p) = state_path() else { return };
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        BACKED_UP.call_once(|| {
            if p.is_file() {
                let _ = std::fs::copy(&p, p.with_extension("json.bak"));
            }
        });
        let tmp = p.with_extension("json.tmp");
        if std::fs::write(&tmp, serde_json::to_string_pretty(self).unwrap_or_default()).is_ok() && std::fs::rename(&tmp, &p).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }

    pub fn touch_project(&mut self, root: &std::path::Path) {
        self.recent_projects.retain(|p| p != root);
        self.recent_projects.insert(0, root.to_path_buf());
        self.recent_projects.truncate(20);
        // Les sessions des projets oubliés partent avec eux.
        let keep = self.recent_projects.clone();
        self.sessions.retain(|p, _| keep.contains(p));
        self.save();
    }
}

/// Favoris et filtre git du dialogue « Ouvrir un projet ». Dans leur propre fichier, relu à
/// chaque ouverture : chaque fenêtre de Tenet garde sa copie de state.json et l'écrit en
/// partant, ce qui écrasait le choix fait dans une autre.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct FolderPrefs {
    pub bookmarks: Vec<PathBuf>,
    pub git_only: bool,
}

impl FolderPrefs {
    fn path() -> Option<PathBuf> {
        Some(crate::platform::state_dir()?.join("tenet").join("folders.json"))
    }

    /// Le fichier, ou à défaut ce qu'en gardait state.json.
    pub fn load(state: &State) -> Self {
        Self::path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_else(|| Self { bookmarks: state.folder_bookmarks.clone(), git_only: state.folder_git_only })
    }

    pub fn save(&self) {
        let Some(p) = Self::path() else { return };
        let Ok(text) = serde_json::to_vec_pretty(self) else { return };
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = p.with_extension(format!("json.{}", std::process::id()));
        if std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, &p).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}
