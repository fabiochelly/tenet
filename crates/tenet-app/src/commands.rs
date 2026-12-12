//! Les commandes de tenet : une seule table, d'où viennent les menus, la palette (Ctrl-P) et
//! les raccourcis. Chaque commande a un id stable (keymap.json) et ses raccourcis par défaut ;
//! `keymap` y applique les personnalisations. Les raccourcis d'édition (F4, Ctrl-Z…) sont
//! traités par l'éditeur lui-même (`Scope::Editor`), les autres par l'application.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Cmd {
    // Fichier
    NewFile,
    OpenFile,
    OpenProject,
    ProjectIcon,
    Save,
    SaveAs,
    SaveAll,
    CloseTab,
    ReopenTab,
    Quit,
    // Édition
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    CopyPath,
    SelectAll,
    Duplicate,
    DeleteLine,
    ToggleComment,
    Find,
    Replace,
    FindNext,
    FindPrev,
    FindInProject,
    ReplaceInProject,
    // Sélection
    NextOccurrence,
    AllOccurrences,
    CursorAbove,
    CursorBelow,
    ColumnMode,
    MoveLineUp,
    MoveLineDown,
    Indent,
    Outdent,
    // Affichage
    ToggleTree,
    ToggleProblems,
    ToggleSeparators,
    SoftWrap,
    ToggleStickyScroll,
    ToggleMinimap,
    MarkdownPreview,
    HexEdit,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    Palette,
    // Aller à
    GotoFile,
    GotoSymbol,
    GotoMember,
    GotoLine,
    GotoDeclaration,
    GotoImplementation,
    GotoSuper,
    GotoTypeDeclaration,
    TypeHierarchy,
    CallHierarchy,
    PrevMember,
    NextMember,
    NextProblem,
    PrevProblem,
    NextTab,
    PrevTab,
    // Éditeurs côte à côte
    SplitRight,
    SplitDown,
    MoveTabToOtherGroup,
    CloseGroup,
    NextGroup,
    // Code
    Complete,
    EmmetExpand,
    ToggleEmmet,
    Fold,
    Unfold,
    FoldAll,
    UnfoldAll,
    Analyze,
    QuickDoc,
    ParameterInfo,
    ExpandSelection,
    ShrinkSelection,
    JoinLines,
    ToggleCase,
    RecentFiles,
    FindUsages,
    Rename,
    // Multibuffer
    OpenMultibuffer,
    MultibufferProblems,
    MultibufferChanges,
    // Refactoriser
    ExtractVariable,
    ExtractConstant,
    ExtractMethod,
    InlineVariable,
    InlineMethod,
    ChangeSignature,
    MoveClass,
    SafeDelete,
    PullMembersUp,
    PushMembersDown,
    ExtractInterface,
    Generate,
    OptimizeImports,
    SurroundWith,
    InsertTemplate,
    EditTemplates,
    ImportClass,
    StringManipulation,
    ShowIntentions,
    AiExplain,
    AiFixSelection,
    AiSecurity,
    ToggleNameStyle,
    ToggleBookmark,
    ShowBookmarks,
    ToggleBlame,
    LocalHistory,
    Terminal,
    ClaudeCode,
    ExternalTerminal,
    Reformat,
    NavBack,
    NavForward,
    // Git
    DiffHead,
    CompareWith,
    CompareFolders,
    GitCommit,
    GitPush,
    GitPull,
    GitOperations,
    GitLog,
    GitShelve,
    GitShelf,
    GitRebase,
    GitContinue,
    GitAbort,
    FileHistory,
    ShowChanges,
    ShowStructure,
    ShowTodo,
    RecentLocations,
    // Outils
    Reindex,
    InstallServers,
    Tools,
    SqlDatabase,
    Databases,
    Docker,
    // Déploiement
    Deployments,
    DeployUploadChanged,
    DeployUploadFile,
    DeployDownloadFile,
    DeployCompare,
    DeployMenu,
    Settings,
    Keymap,
    PhpstanBootstrap,
    HttpRun,
    RunScript,
    RunFile,
    // Débogage
    Debug,
    DebugListen,
    DebugCheck,
    ToggleBreakpoint,
    DebugResume,
    DebugStepOver,
    DebugStepInto,
    DebugStepOut,
    DebugStop,
    DebugRestart,
    DebugRunToCursor,
    DebugEvaluate,
    DebugAddWatch,
    ToggleDebug,
    // Tests
    RunTestsFile,
    RerunTests,
    RerunFailedTests,
    ToggleTests,
    // Aide
    Guide,
    SlowLog,
    About,
}

/// Qui traite le raccourci d'une commande.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// L'application, partout (sauf terminal, bases de données, onglet de données : voir
    /// `App::shortcuts`).
    App,
    /// L'éditeur de code, quand il a le clavier.
    Editor,
    /// Fixé (presse-papiers, Tab, molette) : affiché, pas personnalisable.
    Fixed,
}

/// Une commande : son id stable (keymap.json), son libellé, ses raccourcis par défaut.
pub struct Entry {
    pub cmd: Cmd,
    /// L'id de la commande dans keymap.json (snake_case, ne change pas).
    pub id: &'static str,
    /// Libellé français ; `label()` le donne dans la langue de l'interface.
    pub fr: &'static str,
    /// Raccourcis par défaut, séparés par « · » (« F4 · Alt-J ») ; les gestes de souris
    /// (« Ctrl-clic », « Ctrl-molette ») sont seulement affichés.
    pub default_keys: &'static str,
    pub scope: Scope,
}

use Scope::{App, Editor, Fixed};

const fn e(cmd: Cmd, id: &'static str, label: &'static str, default_keys: &'static str, scope: Scope) -> Entry {
    Entry { cmd, id, fr: label, default_keys, scope }
}

impl Entry {
    pub fn label(&self) -> &'static str {
        crate::i18n::t(self.fr)
    }

    /// Les raccourcis en vigueur (keymap.json appliqué), en français : `i18n::shortcut` les
    /// traduit à l'affichage.
    pub fn keys(&self) -> &'static str {
        crate::keymap::shortcut(self.cmd)
    }
}

/// « Libellé (Ctrl-Maj-K) » avec le raccourci en vigueur, ou le libellé seul.
pub fn with_keys(label: &str, cmd: Cmd) -> String {
    let k = entry(cmd).keys();
    if k.is_empty() { label.to_string() } else { format!("{label} ({})", crate::i18n::shortcut(k)) }
}

pub const ENTRIES: &[Entry] = &[
    e(Cmd::NewFile, "new_file", "Nouveau fichier", "Ctrl-Alt-N", App),
    e(Cmd::OpenFile, "open_file", "Ouvrir un fichier…", "Ctrl-O", App),
    e(Cmd::OpenProject, "open_project", "Ouvrir un projet…", "Ctrl-Maj-O", App),
    e(Cmd::ProjectIcon, "project_icon", "Icône du projet…", "", App),
    e(Cmd::Save, "save", "Enregistrer", "Ctrl-S", App),
    e(Cmd::SaveAs, "save_as", "Enregistrer sous…", "Ctrl-Maj-S", App),
    e(Cmd::SaveAll, "save_all", "Tout enregistrer", "", App),
    e(Cmd::CloseTab, "close_tab", "Fermer l'onglet", "Ctrl-W · Ctrl-F4", App),
    e(Cmd::ReopenTab, "reopen_tab", "Rouvrir l'onglet fermé", "Ctrl-Maj-T", App),
    e(Cmd::Quit, "quit", "Quitter", "", App),
    e(Cmd::Undo, "undo", "Annuler§défaire", "Ctrl-Z", Editor),
    e(Cmd::Redo, "redo", "Rétablir", "Ctrl-Maj-Z", Editor),
    e(Cmd::Cut, "cut", "Couper", "Ctrl-X", Fixed),
    e(Cmd::Copy, "copy", "Copier", "Ctrl-C", Fixed),
    e(Cmd::Paste, "paste", "Coller", "Ctrl-V", Fixed),
    e(Cmd::CopyPath, "copy_path", "Copier le chemin du fichier", "Ctrl-Maj-C", App),
    e(Cmd::SelectAll, "select_all", "Tout sélectionner", "Ctrl-A", Editor),
    e(Cmd::ExpandSelection, "expand_selection", "Étendre la sélection", "Alt-Maj-→", App),
    e(Cmd::ShrinkSelection, "shrink_selection", "Réduire la sélection", "Ctrl-Maj-W · Alt-Maj-←", App),
    e(Cmd::JoinLines, "join_lines", "Joindre les lignes", "Ctrl-Maj-J", App),
    e(Cmd::ToggleCase, "toggle_case", "Majuscules / minuscules", "Ctrl-Maj-U", App),
    e(Cmd::Duplicate, "duplicate_line", "Dupliquer la ligne ou la sélection", "Ctrl-Maj-D", App),
    e(Cmd::DeleteLine, "delete_line", "Supprimer la ligne", "Ctrl-Y", Editor),
    e(Cmd::ToggleComment, "toggle_comment", "Commenter / décommenter", "Ctrl-/ · Ctrl-:", Editor),
    e(Cmd::Find, "find", "Rechercher…", "Ctrl-F", App),
    e(Cmd::Replace, "replace", "Remplacer…", "Ctrl-R", App),
    e(Cmd::FindNext, "find_next", "Occurrence suivante", "F3", App),
    e(Cmd::FindPrev, "find_previous", "Occurrence précédente", "Maj-F3", App),
    e(Cmd::FindInProject, "find_in_project", "Rechercher dans le projet…", "Ctrl-Maj-F", App),
    e(Cmd::ReplaceInProject, "replace_in_project", "Remplacer dans le projet…", "Ctrl-Maj-R", App),
    e(Cmd::NextOccurrence, "next_occurrence", "Ajouter l'occurrence suivante", "F4 · Alt-J", Editor),
    e(Cmd::AllOccurrences, "all_occurrences", "Sélectionner toutes les occurrences", "Ctrl-J · Maj-F4", Editor),
    e(Cmd::CursorAbove, "cursor_above", "Ajouter un curseur au-dessus", "Alt-↑", Editor),
    e(Cmd::CursorBelow, "cursor_below", "Ajouter un curseur au-dessous", "Alt-↓", Editor),
    e(Cmd::ColumnMode, "column_mode", "Mode sélection en colonne", "Alt-Maj-Inser", App),
    e(Cmd::MoveLineUp, "move_line_up", "Monter la ligne", "Ctrl-Maj-↑ · Alt-Maj-↑", Editor),
    e(Cmd::MoveLineDown, "move_line_down", "Descendre la ligne", "Ctrl-Maj-↓ · Alt-Maj-↓", Editor),
    e(Cmd::Indent, "indent", "Indenter", "Tab", Fixed),
    e(Cmd::Outdent, "outdent", "Désindenter", "Maj-Tab", Fixed),
    e(Cmd::ToggleTree, "toggle_tree", "Explorateur", "Alt-1", App),
    e(Cmd::ToggleProblems, "toggle_problems", "Problèmes", "Alt-6", App),
    e(Cmd::ToggleSeparators, "toggle_separators", "Séparateurs de méthodes", "", App),
    e(Cmd::SoftWrap, "soft_wrap", "Retour à la ligne automatique", "", App),
    e(Cmd::ToggleStickyScroll, "toggle_sticky_scroll", "Défilement collant", "", App),
    e(Cmd::ToggleMinimap, "toggle_minimap", "Minimap", "", App),
    e(Cmd::MarkdownPreview, "markdown_preview", "Aperçu Markdown", "Ctrl-Maj-V", App),
    e(Cmd::HexEdit, "hex_edit", "Ouvrir dans l'éditeur hexa", "", App),
    e(Cmd::ZoomIn, "zoom_in", "Agrandir le code", "Ctrl-molette", Fixed),
    e(Cmd::ZoomOut, "zoom_out", "Réduire le code", "Ctrl-molette", Fixed),
    e(Cmd::ZoomReset, "zoom_reset", "Taille du code par défaut", "", App),
    e(Cmd::Palette, "command_palette", "Palette de commandes…", "Ctrl-P", App),
    e(Cmd::GotoFile, "goto_file", "Fichier…", "Ctrl-Maj-N", App),
    e(Cmd::GotoSymbol, "goto_symbol", "Symbole du projet…", "Ctrl-N", App),
    e(Cmd::GotoMember, "goto_method", "Méthode du fichier…", "Ctrl-G", App),
    e(Cmd::GotoLine, "goto_line", "Ligne…", "Ctrl-Maj-G", App),
    e(Cmd::GotoDeclaration, "goto_declaration", "Déclaration", "Ctrl-B · Ctrl-clic", App),
    e(Cmd::GotoImplementation, "goto_implementation", "Implémentation(s)", "Ctrl-Alt-B", App),
    e(Cmd::GotoSuper, "goto_super", "Méthode parente", "Ctrl-Alt-U", App),
    e(Cmd::GotoTypeDeclaration, "goto_type_declaration", "Déclaration du type", "Ctrl-Maj-B", App),
    e(Cmd::TypeHierarchy, "type_hierarchy", "Hiérarchie des types", "Ctrl-H", App),
    e(Cmd::CallHierarchy, "call_hierarchy", "Hiérarchie des appels", "Ctrl-Alt-H", App),
    e(Cmd::PrevMember, "prev_member", "Méthode précédente", "Ctrl-↑", Editor),
    e(Cmd::NextMember, "next_member", "Méthode suivante", "Ctrl-↓", Editor),
    e(Cmd::NextProblem, "next_problem", "Problème suivant", "F2", App),
    e(Cmd::PrevProblem, "prev_problem", "Problème précédent", "Maj-F2", App),
    e(Cmd::ShowIntentions, "show_intentions", "Actions contextuelles…", "Alt-Entrée", App),
    e(Cmd::AiExplain, "ai_explain", "IA : expliquer ce code", "", App),
    e(Cmd::AiFixSelection, "ai_fix_selection", "IA : corriger la sélection", "", App),
    e(Cmd::AiSecurity, "ai_security", "IA : chercher des failles de sécurité", "", App),
    e(Cmd::StringManipulation, "string_manipulation", "Manipulation de texte…", "Alt-M", App),
    e(Cmd::ToggleNameStyle, "toggle_name_style", "Changer de style de nommage", "Alt-Maj-M", App),
    e(Cmd::ToggleBookmark, "toggle_bookmark", "Signet", "F11", App),
    e(Cmd::ShowBookmarks, "show_bookmarks", "Signets…", "Maj-F11", App),
    e(Cmd::ToggleBlame, "toggle_blame", "Annoter avec git blame", "", App),
    e(Cmd::LocalHistory, "local_history", "Historique local du fichier…", "Ctrl-L", App),
    e(Cmd::Terminal, "toggle_terminal", "Terminal", "Alt-F12", App),
    e(Cmd::ClaudeCode, "claude_code", "Claude Code dans le terminal", "", App),
    e(Cmd::ExternalTerminal, "external_terminal", "Ouvrir un terminal externe", "", App),
    e(Cmd::Reformat, "reformat", "Reformater le code", "Ctrl-Alt-L", App),
    e(Cmd::FindUsages, "find_usages", "Rechercher les usages", "Alt-F7", App),
    e(Cmd::OpenMultibuffer, "open_multibuffer", "Ouvrir en multibuffer (résultats, problèmes ou modifications)", "Ctrl-Alt-Maj-M", App),
    e(Cmd::MultibufferProblems, "multibuffer_problems", "Multibuffer : problèmes", "", App),
    e(Cmd::MultibufferChanges, "multibuffer_changes", "Multibuffer : modifications git non commitées", "", App),
    e(Cmd::Rename, "rename", "Renommer…", "Maj-F6", App),
    e(Cmd::ExtractVariable, "extract_variable", "Extraire une variable…", "Ctrl-Alt-V", App),
    e(Cmd::ExtractConstant, "extract_constant", "Extraire une constante…", "Ctrl-Alt-C", App),
    e(Cmd::ExtractMethod, "extract_method", "Extraire une méthode…", "Ctrl-Alt-M", App),
    e(Cmd::InlineVariable, "inline_variable", "Intégrer la variable", "Ctrl-Alt-Maj-N", App),
    e(Cmd::ChangeSignature, "change_signature", "Changer la signature…", "Ctrl-F6", App),
    e(Cmd::MoveClass, "move_class", "Déplacer la classe dans son fichier…", "F6", App),
    e(Cmd::InlineMethod, "inline_method", "Intégrer la méthode…", "", App),
    e(Cmd::SafeDelete, "safe_delete", "Suppression sûre…", "Alt-Suppr", App),
    e(Cmd::PullMembersUp, "pull_members_up", "Monter des membres…", "", App),
    e(Cmd::PushMembersDown, "push_members_down", "Descendre des membres…", "", App),
    e(Cmd::ExtractInterface, "extract_interface", "Extraire une interface…", "", App),
    e(Cmd::Generate, "generate", "Générer…", "Alt-Inser", App),
    e(Cmd::OptimizeImports, "optimize_imports", "Optimiser les imports", "Ctrl-Alt-O", App),
    e(Cmd::SurroundWith, "surround_with", "Entourer de…", "Ctrl-Alt-T", App),
    e(Cmd::InsertTemplate, "insert_template", "Insérer un modèle…", "Ctrl-Alt-J", App),
    e(Cmd::EditTemplates, "edit_templates", "Modèles de code…", "", App),
    e(Cmd::EmmetExpand, "emmet_expand", "Développer l'abréviation Emmet", "Ctrl-Alt-Maj-J", Editor),
    e(Cmd::ToggleEmmet, "toggle_emmet", "Emmet (Tab déploie les abréviations)", "", App),
    e(Cmd::ImportClass, "import_class", "Importer la classe…", "", App),
    e(Cmd::RecentFiles, "recent_files", "Fichiers récents…", "Ctrl-E", App),
    e(Cmd::NavBack, "nav_back", "Retour", "Alt-← · Ctrl-Alt-←", App),
    e(Cmd::NavForward, "nav_forward", "Avancer", "Alt-→ · Ctrl-Alt-→", App),
    e(Cmd::NextTab, "next_tab", "Onglet suivant", "Ctrl-Tab", App),
    e(Cmd::PrevTab, "prev_tab", "Onglet précédent", "Ctrl-Maj-Tab", App),
    e(Cmd::SplitRight, "split_right", "Diviser à droite", "Ctrl-\\", App),
    e(Cmd::SplitDown, "split_down", "Diviser en bas", "Ctrl-Maj-\\", App),
    e(Cmd::MoveTabToOtherGroup, "move_tab_to_other_group", "Déplacer l'onglet dans l'autre groupe", "", App),
    e(Cmd::CloseGroup, "close_group", "Fermer le groupe", "", App),
    e(Cmd::NextGroup, "next_group", "Groupe suivant", "Alt-Tab · Ctrl-Alt-Tab", App),
    e(Cmd::Complete, "complete", "Compléter", "Ctrl-Espace", Editor),
    e(Cmd::QuickDoc, "quick_doc", "Documentation rapide", "Ctrl-Q", App),
    e(Cmd::ParameterInfo, "parameter_info", "Infos sur les paramètres", "Ctrl-Maj-P", App),
    e(Cmd::Fold, "fold", "Replier le bloc", "Ctrl-moins", Editor),
    e(Cmd::Unfold, "unfold", "Déplier le bloc", "Ctrl-plus", Editor),
    e(Cmd::FoldAll, "fold_all", "Replier toutes les méthodes", "Ctrl-Maj-moins", Editor),
    e(Cmd::UnfoldAll, "unfold_all", "Tout déplier", "Ctrl-Maj-plus", Editor),
    e(Cmd::Analyze, "analyze", "Analyser le fichier (PHPStan, ruff, basedpyright)", "F9", App),
    e(Cmd::DiffHead, "diff_head", "Comparer avec la version git (HEAD)", "Ctrl-Alt-D", App),
    e(Cmd::ShowChanges, "show_changes", "Fichiers modifiés (git)", "Alt-0", App),
    e(Cmd::CompareWith, "compare_with", "Comparer avec un fichier…", "", App),
    e(Cmd::CompareFolders, "compare_folders", "Comparer deux dossiers…", "", App),
    e(Cmd::GitCommit, "git_commit", "Valider (commit)…", "Ctrl-K", App),
    e(Cmd::GitPush, "git_push", "Pousser (push)", "Ctrl-Maj-K", App),
    e(Cmd::GitPull, "git_pull", "Mettre à jour le projet (pull)", "Ctrl-T", App),
    e(Cmd::GitLog, "git_log", "Journal git", "Alt-9", App),
    e(Cmd::FileHistory, "file_history", "Historique git du fichier", "", App),
    e(Cmd::GitOperations, "git_operations", "Branches et opérations git…", "Alt-`", App),
    e(Cmd::GitShelve, "git_shelve", "Mettre de côté (shelve)…", "", App),
    e(Cmd::GitShelf, "git_shelf", "Mises de côté (shelf, stash)…", "", App),
    e(Cmd::GitRebase, "git_rebase", "Rebaser la branche courante sur…", "", App),
    e(Cmd::GitContinue, "git_continue", "Continuer le rebase ou le cherry-pick", "", App),
    e(Cmd::GitAbort, "git_abort", "Abandonner le rebase ou le cherry-pick", "", App),
    e(Cmd::ShowStructure, "show_structure", "Structure du fichier", "Alt-7", App),
    e(Cmd::ShowTodo, "show_todo", "TODO et FIXME du projet", "", App),
    e(Cmd::RecentLocations, "recent_locations", "Emplacements récents", "Ctrl-Maj-E", App),
    e(Cmd::Reindex, "reindex", "Réindexer le projet", "", App),
    e(Cmd::InstallServers, "install_servers", "Installer les serveurs de langage (LSP)", "", App),
    e(Cmd::Tools, "tools", "Outils externes (télécharger ruff, llama-server…)", "", App),
    e(Cmd::Databases, "databases", "Bases de données", "Alt-8", App),
    e(Cmd::Docker, "docker", "Docker", "", App),
    e(Cmd::DeployMenu, "deploy_menu", "Menu de déploiement (puis Ctrl-U envoyer, Ctrl-D comparer)", "Ctrl-D", App),
    e(Cmd::Deployments, "deployments", "Déploiements…", "", App),
    e(Cmd::DeployUploadChanged, "deploy_upload_changed", "Envoyer les fichiers non commités", "", App),
    e(Cmd::DeployUploadFile, "deploy_upload_file", "Envoyer le fichier sur le serveur", "Ctrl-Alt-Maj-X", App),
    e(Cmd::DeployDownloadFile, "deploy_download_file", "Récupérer le fichier du serveur", "", App),
    e(Cmd::DeployCompare, "deploy_compare", "Comparer avec la version du serveur", "", App),
    e(Cmd::SqlDatabase, "sql_database", "Base SQL du projet (validation des requêtes)…", "", App),
    e(Cmd::Settings, "open_settings", "Réglages (settings.json)", "F1 · Ctrl-Alt-S", App),
    e(Cmd::Keymap, "keyboard_shortcuts", "Raccourcis clavier (keymap.json)", "", App),
    e(Cmd::PhpstanBootstrap, "phpstan_bootstrap", "Constantes déclarées pour PHPStan", "", App),
    // Traité par l'éditeur (fichiers .http seulement) : Ctrl-Entrée reste libre ailleurs.
    e(Cmd::HttpRun, "http_run", "Exécuter la requête HTTP", "Ctrl-Entrée", Editor),
    e(Cmd::RunScript, "run_script", "Lancer un script du projet…", "F10", App),
    e(Cmd::RunFile, "run_file", "Lancer le fichier courant", "F5", App),
    e(Cmd::Debug, "debug", "Déboguer le fichier ou le test courant", "Maj-F9", App),
    e(Cmd::DebugListen, "debug_listen", "Écouter les connexions Xdebug (PHP)", "", App),
    e(Cmd::DebugCheck, "debug_check", "Valider la configuration du débogage", "", App),
    e(Cmd::ToggleBreakpoint, "toggle_breakpoint", "Point d'arrêt sur la ligne", "Ctrl-F8", App),
    // F9 reprend aussi pendant une pause (comme IntelliJ) ; hors pause, F9 reste « Analyser ».
    e(Cmd::DebugResume, "debug_resume", "Continuer (débogage)", "", App),
    e(Cmd::DebugStepOver, "debug_step_over", "Pas à pas principal", "F8", App),
    e(Cmd::DebugStepInto, "debug_step_into", "Pas à pas détaillé (entrer)", "F7", App),
    e(Cmd::DebugStepOut, "debug_step_out", "Sortir de la fonction", "Maj-F8", App),
    e(Cmd::DebugStop, "debug_stop", "Arrêter le débogage", "Ctrl-F2", App),
    e(Cmd::DebugRestart, "debug_restart", "Redémarrer le débogage", "Ctrl-F5", App),
    e(Cmd::DebugRunToCursor, "debug_run_to_cursor", "Exécuter jusqu'au curseur", "Alt-F9", App),
    e(Cmd::DebugEvaluate, "debug_evaluate", "Évaluer l'expression…", "Alt-F8", App),
    e(Cmd::DebugAddWatch, "debug_add_watch", "Ajouter à la surveillance", "", App),
    e(Cmd::ToggleDebug, "toggle_debug", "Débogueur", "Alt-5", App),
    e(Cmd::RunTestsFile, "run_tests_file", "Lancer les tests du fichier", "Ctrl-Maj-F10", App),
    e(Cmd::RerunTests, "rerun_tests", "Relancer les derniers tests", "Maj-F10", App),
    e(Cmd::RerunFailedTests, "rerun_failed_tests", "Relancer les échecs", "", App),
    e(Cmd::ToggleTests, "toggle_tests", "Résultats des tests", "", App),
    e(Cmd::Guide, "guide", "Guide interactif…", "Maj-F1", App),
    e(Cmd::SlowLog, "slow_log", "Journal des lenteurs et des plantages", "", App),
    e(Cmd::About, "about", "À propos de tenet", "", App),
];

pub fn entry(cmd: Cmd) -> &'static Entry {
    ENTRIES.iter().find(|e| e.cmd == cmd).expect("commande sans entrée")
}

/// Menus : (titre, commandes ; None = séparateur).
pub const MENUS: &[(&str, &[Option<Cmd>])] = &[
    (
        "Fichier",
        &[
            Some(Cmd::NewFile),
            Some(Cmd::OpenFile),
            Some(Cmd::OpenProject),
            None,
            Some(Cmd::Save),
            Some(Cmd::SaveAs),
            Some(Cmd::SaveAll),
            None,
            Some(Cmd::CloseTab),
            Some(Cmd::ReopenTab),
            None,
            Some(Cmd::Quit),
        ],
    ),
    (
        "Édition",
        &[
            Some(Cmd::Undo),
            Some(Cmd::Redo),
            None,
            Some(Cmd::Cut),
            Some(Cmd::Copy),
            Some(Cmd::Paste),
            Some(Cmd::CopyPath),
            None,
            Some(Cmd::Duplicate),
            Some(Cmd::DeleteLine),
            Some(Cmd::JoinLines),
            Some(Cmd::ToggleCase),
            Some(Cmd::ToggleNameStyle),
            Some(Cmd::StringManipulation),
            Some(Cmd::ShowIntentions),
            Some(Cmd::ToggleComment),
            None,
            Some(Cmd::Find),
            Some(Cmd::Replace),
            Some(Cmd::FindNext),
            Some(Cmd::FindPrev),
            Some(Cmd::FindInProject),
            Some(Cmd::ReplaceInProject),
        ],
    ),
    (
        "Sélection",
        &[
            Some(Cmd::SelectAll),
            Some(Cmd::ExpandSelection),
            Some(Cmd::ShrinkSelection),
            None,
            Some(Cmd::NextOccurrence),
            Some(Cmd::AllOccurrences),
            Some(Cmd::CursorAbove),
            Some(Cmd::CursorBelow),
            Some(Cmd::ColumnMode),
            None,
            Some(Cmd::MoveLineUp),
            Some(Cmd::MoveLineDown),
            Some(Cmd::Indent),
            Some(Cmd::Outdent),
        ],
    ),
    (
        "Affichage",
        &[
            Some(Cmd::Palette),
            None,
            Some(Cmd::ToggleTree),
            Some(Cmd::ShowChanges),
            Some(Cmd::ShowStructure),
            Some(Cmd::ShowTodo),
            Some(Cmd::ToggleProblems),
            Some(Cmd::ToggleSeparators),
            Some(Cmd::SoftWrap),
            Some(Cmd::ToggleStickyScroll),
            Some(Cmd::ToggleMinimap),
            Some(Cmd::MarkdownPreview),
            Some(Cmd::HexEdit),
            None,
            Some(Cmd::SplitRight),
            Some(Cmd::SplitDown),
            Some(Cmd::MoveTabToOtherGroup),
            Some(Cmd::NextGroup),
            Some(Cmd::CloseGroup),
            None,
            Some(Cmd::ZoomIn),
            Some(Cmd::ZoomOut),
            Some(Cmd::ZoomReset),
        ],
    ),
    (
        "Aller à",
        &[
            Some(Cmd::GotoFile),
            Some(Cmd::RecentFiles),
            Some(Cmd::GotoSymbol),
            Some(Cmd::GotoMember),
            Some(Cmd::GotoLine),
            Some(Cmd::GotoDeclaration),
            Some(Cmd::GotoImplementation),
            Some(Cmd::GotoSuper),
            Some(Cmd::GotoTypeDeclaration),
            Some(Cmd::FindUsages),
            Some(Cmd::OpenMultibuffer),
            Some(Cmd::MultibufferProblems),
            Some(Cmd::MultibufferChanges),
            Some(Cmd::TypeHierarchy),
            Some(Cmd::CallHierarchy),
            Some(Cmd::RecentLocations),
            None,
            Some(Cmd::NavBack),
            Some(Cmd::NavForward),
            Some(Cmd::ToggleBookmark),
            Some(Cmd::ShowBookmarks),
            None,
            Some(Cmd::PrevMember),
            Some(Cmd::NextMember),
            Some(Cmd::NextProblem),
            Some(Cmd::PrevProblem),
            None,
            Some(Cmd::NextTab),
            Some(Cmd::PrevTab),
        ],
    ),
    ("Code", &[Some(Cmd::Complete), Some(Cmd::Generate), Some(Cmd::SurroundWith), Some(Cmd::InsertTemplate), Some(Cmd::EmmetExpand), Some(Cmd::ToggleEmmet), Some(Cmd::OptimizeImports), Some(Cmd::EditTemplates), None, Some(Cmd::Rename), Some(Cmd::Reformat), None, Some(Cmd::Fold), Some(Cmd::Unfold), Some(Cmd::FoldAll), Some(Cmd::UnfoldAll), None, Some(Cmd::Analyze), Some(Cmd::CompareWith), None, Some(Cmd::AiExplain), Some(Cmd::AiFixSelection), Some(Cmd::AiSecurity)]),
    (
        "Refactoriser",
        &[Some(Cmd::Rename), Some(Cmd::ChangeSignature), Some(Cmd::SafeDelete), None, Some(Cmd::ExtractVariable), Some(Cmd::ExtractConstant), Some(Cmd::ExtractMethod), Some(Cmd::ExtractInterface), Some(Cmd::InlineVariable), Some(Cmd::InlineMethod), None, Some(Cmd::MoveClass), Some(Cmd::PullMembersUp), Some(Cmd::PushMembersDown)],
    ),
    ("Git", &[Some(Cmd::GitCommit), Some(Cmd::GitPush), Some(Cmd::GitPull), None, Some(Cmd::GitOperations), Some(Cmd::GitLog), Some(Cmd::FileHistory), None, Some(Cmd::GitShelve), Some(Cmd::GitShelf), Some(Cmd::GitRebase), Some(Cmd::GitContinue), Some(Cmd::GitAbort), None, Some(Cmd::DiffHead), Some(Cmd::ToggleBlame), Some(Cmd::LocalHistory)]),
    ("Déploiement", &[Some(Cmd::DeployUploadChanged), Some(Cmd::DeployUploadFile), Some(Cmd::DeployDownloadFile), Some(Cmd::DeployCompare), None, Some(Cmd::DeployMenu), Some(Cmd::Deployments)]),
    ("Outils", &[Some(Cmd::Terminal), Some(Cmd::ClaudeCode), Some(Cmd::ExternalTerminal), Some(Cmd::Databases), Some(Cmd::Docker), Some(Cmd::HttpRun), None, Some(Cmd::RunFile), Some(Cmd::RunScript), Some(Cmd::RunTestsFile), Some(Cmd::RerunTests), Some(Cmd::RerunFailedTests), Some(Cmd::ToggleTests), None, Some(Cmd::Debug), Some(Cmd::DebugListen), Some(Cmd::DebugCheck), Some(Cmd::ToggleBreakpoint), Some(Cmd::DebugRunToCursor), Some(Cmd::DebugEvaluate), Some(Cmd::ToggleDebug), None, Some(Cmd::Settings), Some(Cmd::Keymap), Some(Cmd::Reindex), Some(Cmd::Tools), Some(Cmd::InstallServers), Some(Cmd::SqlDatabase), Some(Cmd::PhpstanBootstrap)]),
    ("Aide", &[Some(Cmd::Guide), Some(Cmd::Palette), None, Some(Cmd::SlowLog), Some(Cmd::About)]),
];

/// Le menu principal (hamburger) : ces commandes à plat…
pub const MAIN_TOP: &[Cmd] = &[Cmd::Palette, Cmd::Guide, Cmd::OpenProject, Cmd::OpenFile, Cmd::NewFile, Cmd::Save, Cmd::Find, Cmd::FindInProject, Cmd::ReplaceInProject, Cmd::Settings, Cmd::About, Cmd::Quit];
/// … et ces sous-menus (titres de `MENUS`), dans l'ordre.
pub const MAIN_SUBMENUS: &[&str] = &["Édition", "Sélection", "Aller à", "Code", "Refactoriser", "Git", "Affichage", "Outils"];

/// macOS : les commandes du menu de l'application (« Tenet », dans la barre des menus du
/// système), retirées des autres menus comme le veut l'usage.
pub const MAC_APP_MENU: &[Cmd] = &[Cmd::About, Cmd::Settings, Cmd::Quit];

/// macOS : les menus de la barre des menus native, après celui de l'application : ceux de
/// `MENUS`, sans les commandes de `MAC_APP_MENU` (ni les séparateurs que leur départ laisse en
/// tête, en fin ou en double). Le menu Fenêtre du système se place avant « Aide ».
pub fn mac_menus() -> Vec<(&'static str, Vec<Option<Cmd>>)> {
    MENUS
        .iter()
        .map(|(title, items)| {
            let mut out: Vec<Option<Cmd>> = Vec::with_capacity(items.len());
            for it in items.iter().filter(|it| !it.is_some_and(|c| MAC_APP_MENU.contains(&c))) {
                if it.is_none() && out.last().is_none_or(Option::is_none) {
                    continue;
                }
                out.push(*it);
            }
            if out.last().is_some_and(Option::is_none) {
                out.pop();
            }
            (*title, out)
        })
        .collect()
}

/// macOS : le menu de la barre des menus où se trouve la commande (titre français de `MENUS`),
/// ou None pour celles du menu de l'application.
pub fn mac_menu_of(cmd: Cmd) -> Option<&'static str> {
    mac_menus().into_iter().find(|(_, items)| items.contains(&Some(cmd))).map(|(t, _)| t)
}

/// Le sous-menu du menu principal où se trouve la commande.
pub fn main_submenu(cmd: Cmd) -> Option<&'static str> {
    MAIN_SUBMENUS.iter().copied().find(|title| MENUS.iter().any(|(m, items)| m == title && items.contains(&Some(cmd))))
}

/// L'icône d'une commande, dans le menu et la palette.
pub fn icon(cmd: Cmd) -> Option<crate::icons::Icon> {
    use crate::icons::Icon as I;
    Some(match cmd {
        Cmd::NewFile => I::FilePlus,
        Cmd::OpenFile => I::FileText,
        Cmd::OpenProject => I::Open,
        Cmd::ProjectIcon => I::IjImage,
        Cmd::Save | Cmd::SaveAs | Cmd::SaveAll => I::Save,
        Cmd::CloseTab => I::Cross,
        Cmd::ReopenTab => I::History,
        Cmd::Quit => I::Quit,
        Cmd::Undo => I::Undo,
        Cmd::Redo => I::Redo,
        Cmd::Cut => I::Cut,
        Cmd::Copy | Cmd::CopyPath => I::Copy,
        Cmd::Paste => I::Paste,
        Cmd::Duplicate => I::Duplicates,
        Cmd::DeleteLine => I::Trash,
        Cmd::ToggleComment => I::Code,
        Cmd::Find | Cmd::Replace | Cmd::FindNext | Cmd::FindPrev => I::Find,
        Cmd::FindInProject | Cmd::ReplaceInProject => I::Magnifier,
        Cmd::SelectAll | Cmd::NextOccurrence | Cmd::AllOccurrences | Cmd::CursorAbove | Cmd::CursorBelow | Cmd::ColumnMode => I::Rows,
        Cmd::MoveLineUp | Cmd::MoveLineDown | Cmd::Indent | Cmd::Outdent => I::Columns,
        Cmd::ToggleTree => I::IjProject,
        Cmd::ToggleProblems | Cmd::NextProblem | Cmd::PrevProblem | Cmd::Analyze => I::Problems,
        Cmd::ToggleSeparators => I::Eye,
        Cmd::SoftWrap => I::Columns,
        Cmd::ToggleStickyScroll => I::Rows,
        Cmd::ToggleMinimap => I::Eye,
        Cmd::MarkdownPreview => I::Columns,
        Cmd::HexEdit => I::Code,
        Cmd::ZoomIn | Cmd::ZoomOut | Cmd::ZoomReset => I::Magnifier,
        Cmd::Palette => I::Command,
        Cmd::GotoFile => I::Files,
        Cmd::GotoSymbol => I::Tag,
        Cmd::GotoMember | Cmd::PrevMember | Cmd::NextMember => I::Code,
        Cmd::GotoLine => I::GotoLine,
        Cmd::GotoDeclaration => I::Goto,
        Cmd::GotoImplementation => I::IjInterface,
        Cmd::GotoSuper => I::IjClassAbstract,
        Cmd::GotoTypeDeclaration => I::IjClass,
        Cmd::TypeHierarchy => I::IjClassAbstract,
        Cmd::CallHierarchy => I::IjMethod,
        Cmd::NextTab | Cmd::PrevTab => I::FileText,
        Cmd::SplitRight => I::Columns,
        Cmd::SplitDown => I::Rows,
        Cmd::MoveTabToOtherGroup => I::Split,
        Cmd::NextGroup => I::Goto,
        Cmd::CloseGroup => I::Cross,
        Cmd::Complete => I::Sparkle,
        Cmd::QuickDoc => I::Info,
        Cmd::ExpandSelection | Cmd::ShrinkSelection => I::Rows,
        Cmd::JoinLines => I::Rows,
        Cmd::ToggleCase => I::Edit,
        Cmd::RecentFiles => I::History,
        Cmd::FindUsages => I::Find,
        Cmd::OpenMultibuffer | Cmd::MultibufferProblems | Cmd::MultibufferChanges => I::Layers,
        Cmd::ToggleBookmark | Cmd::ShowBookmarks => I::Tag,
        Cmd::StringManipulation | Cmd::ToggleNameStyle | Cmd::ShowIntentions => I::Edit,
        Cmd::ToggleBlame => I::GitBranch,
        Cmd::LocalHistory => I::History,
        Cmd::Terminal => I::Terminal,
        Cmd::ClaudeCode | Cmd::AiExplain | Cmd::AiFixSelection | Cmd::AiSecurity => I::Sparkle,
        Cmd::ExternalTerminal => I::Open,
        Cmd::Reformat => I::Rows,
        Cmd::Rename => I::Edit,
        Cmd::ExtractVariable | Cmd::ExtractConstant | Cmd::ExtractMethod | Cmd::InlineVariable | Cmd::InlineMethod | Cmd::ChangeSignature => I::Code,
        Cmd::MoveClass => I::FilePlus,
        Cmd::Generate | Cmd::InsertTemplate | Cmd::SurroundWith | Cmd::EmmetExpand | Cmd::ToggleEmmet => I::Code,
        Cmd::SafeDelete => I::Trash,
        Cmd::PullMembersUp | Cmd::PushMembersDown => I::IjClassAbstract,
        Cmd::ExtractInterface => I::IjInterface,
        Cmd::OptimizeImports | Cmd::ImportClass => I::Rows,
        Cmd::EditTemplates => I::Edit,
        Cmd::NavBack => I::Undo,
        Cmd::NavForward => I::Redo,
        Cmd::ParameterInfo => I::Code,
        Cmd::Fold | Cmd::FoldAll => I::Fold,
        Cmd::Unfold | Cmd::UnfoldAll => I::Unfold,
        Cmd::DiffHead => I::IjVcsDiff,
        Cmd::GitCommit => I::IjCommit,
        Cmd::CompareWith => I::Compare,
        Cmd::CompareFolders => I::IjFolder,
        Cmd::GitPush => I::Push,
        Cmd::GitPull => I::Pull,
        Cmd::GitOperations => I::GitBranch,
        Cmd::GitLog => I::IjCommit,
        Cmd::GitShelve | Cmd::GitShelf => I::Stash,
        Cmd::GitRebase => I::GitBranch,
        Cmd::GitContinue => I::Play,
        Cmd::GitAbort => I::Stop,
        Cmd::FileHistory => I::History,
        Cmd::ShowChanges => I::IjChanges,
        Cmd::ShowStructure => I::IjStructure,
        Cmd::ShowTodo => I::Check,
        Cmd::RecentLocations => I::History,
        Cmd::Reindex => I::Revert,
        Cmd::InstallServers | Cmd::Tools => I::Pull,
        Cmd::SqlDatabase => I::IjSql,
        Cmd::Databases => I::Database,
        Cmd::Docker => I::IjDocker,
        Cmd::Deployments | Cmd::DeployMenu | Cmd::DeployUploadChanged | Cmd::DeployUploadFile => I::Push,
        Cmd::DeployDownloadFile => I::Pull,
        Cmd::DeployCompare => I::Compare,
        Cmd::Settings => I::Settings,
        Cmd::Keymap => I::Command,
        Cmd::PhpstanBootstrap => I::Link,
        Cmd::HttpRun => I::Goto,
        Cmd::RunScript | Cmd::RunFile => I::Bolt,
        Cmd::RunTestsFile | Cmd::RerunTests | Cmd::RerunFailedTests => I::Bolt,
        Cmd::ToggleTests => I::IjTestRoot,
        Cmd::Debug | Cmd::DebugListen | Cmd::DebugCheck | Cmd::ToggleBreakpoint | Cmd::DebugResume | Cmd::DebugStepOver | Cmd::DebugStepInto | Cmd::DebugStepOut | Cmd::DebugStop | Cmd::DebugRestart | Cmd::DebugRunToCursor | Cmd::DebugEvaluate | Cmd::DebugAddWatch | Cmd::ToggleDebug => I::Bolt,
        Cmd::Guide => I::Help,
        Cmd::SlowLog => I::Bolt,
        Cmd::About => I::Info,
    })
}

/// Le groupe d'une commande (le titre de son menu), pour la palette.
pub fn group(cmd: Cmd) -> &'static str {
    MENUS.iter().find(|(_, items)| items.contains(&Some(cmd))).map_or("", |(t, _)| crate::i18n::t(t))
}

/// Autres mots qui trouvent une commande dans la palette.
pub fn keywords(cmd: Cmd) -> &'static str {
    match cmd {
        Cmd::DiffHead => "diff git head compare différences",
        Cmd::SoftWrap => "soft wrap word wrap retour ligne lignes longues coupure",
        Cmd::EmmetExpand | Cmd::ToggleEmmet => "emmet zen coding html css jsx abréviation abbreviation expand développer balises tags",
        Cmd::ToggleStickyScroll => "sticky scroll lines en-têtes headers figées collantes classe méthode",
        Cmd::ToggleMinimap => "minimap mini map miniature aperçu overview sublime",
        Cmd::ColumnMode => "column selection colonne rectangle bloc block multicurseur",
        Cmd::InstallServers => "lsp language server intelephense typescript pyright basedpyright npm node installer serveur",
        Cmd::Tools => "outils tools dépendances dependencies télécharger download installer install llama llama-server modèle model gguf ruff ty oxlint node npm police font emoji git",
        Cmd::DeployMenu => "deploy deployment déploiement menu envoyer comparer upload compare serveur",
        Cmd::Deployments => "deploy deployment déploiement ssh sftp serveur server upload download",
        Cmd::DeployUploadChanged => "deploy upload envoyer non commités modifiés changed sftp serveur",
        Cmd::DeployUploadFile => "deploy upload envoyer fichier sftp serveur",
        Cmd::DeployDownloadFile => "deploy download récupérer télécharger fichier sftp serveur",
        Cmd::DeployCompare => "deploy compare comparer serveur distant remote diff",
        Cmd::Databases => "database base donnees mysql sql requete table grid",
        Cmd::Docker => "docker conteneurs containers compose images volumes réseaux networks podman ps logs journaux",
        Cmd::Debug => "debug debugger déboguer débogueur breakpoint point arrêt xdebug debugpy node lldb",
        Cmd::DebugListen => "xdebug php listen écouter téléphone phone web requête debug",
        Cmd::DebugRunToCursor => "debug run to cursor exécuter jusqu'au curseur ligne continuer",
        Cmd::DebugEvaluate => "debug evaluate expression évaluer valeur inspecter",
        Cmd::DebugAddWatch => "debug watch surveiller surveillance expression",
        Cmd::DebugCheck => "debug validation valider diagnostic xdebug pare-feu firewall port ufw docker",
        Cmd::ToggleBreakpoint => "breakpoint point arrêt debug",
        Cmd::SqlDatabase => "sql database base mysql schema requete query validation",
        Cmd::GitCommit => "git commit valider message",
        Cmd::CompareWith => "diff compare comparer fichier deux fichiers",
        Cmd::CompareFolders => "diff compare comparer dossiers répertoires folders directories araxis sync synchroniser",
        Cmd::GitPush => "git push pousser envoyer",
        Cmd::GitPull => "git pull update mettre à jour tirer",
        Cmd::GitLog => "git log journal commits historique graphe",
        Cmd::FileHistory => "git log fichier historique blame commits",
        Cmd::GitOperations => "git branch branches checkout switch stash fetch vcs",
        Cmd::GitShelve => "git shelve shelf stash mettre de côté hunks blocs",
        Cmd::GitShelf => "git shelf shelve stash unshelve unstash mises de côté réappliquer",
        Cmd::GitRebase => "git rebase interactive interactif squash fixup reword",
        Cmd::GitContinue => "git rebase cherry-pick revert continue continuer conflit",
        Cmd::GitAbort => "git rebase cherry-pick revert abort abandonner annuler",
        Cmd::ShowChanges => "git status changes modifications commit",
        Cmd::ShowStructure => "outline structure méthodes",
        Cmd::ShowTodo => "todo fixme xxx hack tâches à faire notes",
        Cmd::RecentLocations => "recent locations emplacements récents modifications historique navigation",
        Cmd::GotoMember => "outline méthodes fonctions",
        Cmd::GotoSymbol => "classe symbol",
        Cmd::ProjectIcon => "project icon logo favicon image svg icône projet choisir",
        Cmd::Settings => "settings preferences options json",
        Cmd::Keymap => "keymap keybindings shortcuts raccourcis touches clavier keyboard json",
        Cmd::FindNext | Cmd::FindPrev => "find next previous suivant précédent occurrence recherche",
        Cmd::Analyze => "phpstan ruff pyright lint inspect",
        Cmd::FindInProject => "grep rg search",
        Cmd::GotoFile => "fd fichier open",
        Cmd::QuickDoc => "doc documentation quick hover aide help",
        Cmd::ExpandSelection => "extend select expand agrandir",
        Cmd::ShrinkSelection => "shrink select reduce",
        Cmd::JoinLines => "join lines fusionner",
        Cmd::ToggleCase => "upper lower case majuscule minuscule",
        Cmd::RecentFiles => "recent files récents historique",
        Cmd::FindUsages => "usages references find usages références utilisations",
        Cmd::OpenMultibuffer => "multibuffer multi buffer extraits excerpts zed éditer résultats recherche usages",
        Cmd::MultibufferProblems => "multibuffer extraits problèmes erreurs avertissements diagnostics corriger",
        Cmd::MultibufferChanges => "multibuffer extraits git diff hunks blocs modifications non commitées changes",
        Cmd::GotoImplementation => "implementation implémentation implements subclass sous-classe override redéfinition inheritors héritiers",
        Cmd::GotoSuper => "super method méthode parente parent override redéfinit base",
        Cmd::GotoTypeDeclaration => "type declaration déclaration du type class classe variable",
        Cmd::TypeHierarchy => "type hierarchy hiérarchie classes parents enfants subclasses héritage",
        Cmd::CallHierarchy => "call hierarchy hiérarchie appels callers callees appelants appelés",
        Cmd::Rename => "rename refactor renommer variable méthode fonction classe symbole nom",
        Cmd::ExtractVariable => "refactor extract variable introduce extraire introduire",
        Cmd::ExtractConstant => "refactor extract constant introduce extraire const define",
        Cmd::ExtractMethod => "refactor extract method function extraire fonction",
        Cmd::InlineVariable => "refactor inline variable intégrer remplacer",
        Cmd::ChangeSignature => "refactor change signature parameters paramètres arguments",
        Cmd::MoveClass => "refactor move class déplacer classe fichier",
        Cmd::InlineMethod => "refactor inline method function intégrer méthode fonction remplacer appel",
        Cmd::SafeDelete => "refactor safe delete suppression sûre supprimer remove unused inutilisé usages",
        Cmd::PullMembersUp => "refactor pull members up monter membres classe parente parent superclass",
        Cmd::PushMembersDown => "refactor push members down descendre membres classes filles subclass",
        Cmd::ExtractInterface => "refactor extract interface abstract class extraire interface classe abstraite implements",
        Cmd::Generate => "generate getter setter constructor constructeur implement override tostring init repr dataclass phpdoc générer",
        Cmd::OptimizeImports => "optimize imports use organiser trier unused inutilisés",
        Cmd::SurroundWith => "surround with if try catch foreach while region entourer",
        Cmd::InsertTemplate => "live template snippet modèle abréviation insert",
        Cmd::EditTemplates => "live templates snippets modèles templates.json",
        Cmd::ImportClass => "import use classe auto-import",
        Cmd::ToggleBookmark => "bookmark signet marque",
        Cmd::StringManipulation => "string manipulation case camel snake kebab escape encode base64 url html sort lines duplicate align increment hash md5 sha",
        Cmd::ShowIntentions => "intention quick fix alt enter action bulb replace quotes",
        Cmd::ToggleNameStyle => "camel snake kebab pascal case style toggle switch",
        Cmd::ShowBookmarks => "bookmarks signets liste",
        Cmd::ToggleBlame => "git blame annotate auteur",
        Cmd::LocalHistory => "local history historique versions revert restaurer",
        Cmd::Terminal => "terminal shell console intégré",
        Cmd::ClaudeCode => "claude code ia ai agent terminal",
        Cmd::ExternalTerminal => "terminal externe shell console",
        Cmd::Reformat => "format reformat indent indentation formater",
        Cmd::NavBack => "back navigate previous location retour",
        Cmd::NavForward => "forward navigate next location",
        Cmd::RunFile => "run file fichier lancer exécuter courant php node python bash go ruby deno tsx cargo script",
        Cmd::RunScript => "run script scripts npm pnpm yarn bun composer make makefile package.json lancer exécuter dev build start serve watch tâche task",
        Cmd::HttpRun => "http client rest api request requête curl run exécuter envoyer send",
        Cmd::RunTestsFile | Cmd::RerunTests | Cmd::RerunFailedTests | Cmd::ToggleTests => "test tests phpunit pest jest vitest cargo run lancer exécuter unit unitaires",
        Cmd::ParameterInfo => "parameters paramètres signature arguments hint",
        Cmd::MarkdownPreview => "markdown md preview aperçu readme rendu",
        Cmd::SplitRight | Cmd::SplitDown | Cmd::MoveTabToOtherGroup | Cmd::CloseGroup | Cmd::NextGroup => "split splitter diviser division côte à côte side by side groupe group éditeurs editors vertical horizontal unsplit volet pane",
        Cmd::HexEdit => "hex hexa hexadécimal hexadecimal binaire binary octets bytes éditeur editor dump xxd",
        Cmd::SlowLog => "lent lenteur slow performance gel freeze plantage crash journal log watchdog chien de garde",
        Cmd::Guide => "guide aide help tutoriel tutorial comment how pas à pas didacticiel",
        _ => "",
    }
}

/// La couleur d'un groupe de commandes, dans la palette (Ctrl-Maj-A) : une par menu.
pub fn tint(cmd: Cmd) -> egui::Color32 {
    use crate::theme::rgb;
    let name = MENUS.iter().find(|(_, items)| items.contains(&Some(cmd))).map_or("", |(t, _)| *t);
    rgb(match name {
        "Fichier" => 0x7aa2f7,
        "Édition" => 0x9ece6a,
        "Sélection" => 0x73daca,
        "Affichage" => 0xbb9af7,
        "Aller à" => 0x2ac3de,
        "Code" | "Refactoriser" => 0xe0af68,
        "Git" => 0xff9e64,
        "Déploiement" => 0xf7768e,
        "Outils" => 0x7dcfff,
        _ => 0x9aa5ce,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_menus_move_app_commands_and_keep_the_rest() {
        let menus = mac_menus();
        assert_eq!(menus.len(), MENUS.len());
        for ((title, items), (t2, orig)) in menus.iter().zip(MENUS) {
            assert_eq!(title, t2);
            // Ni séparateur en tête, en fin, ni deux de suite.
            assert!(items.first().is_none_or(Option::is_some), "{title}");
            assert!(items.last().is_none_or(Option::is_some), "{title}");
            assert!(!items.windows(2).any(|w| w[0].is_none() && w[1].is_none()), "{title}");
            for c in orig.iter().flatten() {
                assert_eq!(items.contains(&Some(*c)), !MAC_APP_MENU.contains(c), "{title} : {c:?}");
            }
        }
        assert_eq!(mac_menu_of(Cmd::Quit), None);
        assert_eq!(mac_menu_of(Cmd::Keymap), Some("Outils"));
        assert_eq!(mac_menu_of(Cmd::SlowLog), Some("Aide"));
    }
}
