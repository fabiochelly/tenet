//! tenet : un IDE pour PHP, Python, HTML, JS et CSS, rapide et à la main de Fabio.
// Windows : une application graphique, sans fenêtre de console (sauf en debug).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod emmet;
mod heat;
mod emoji;
mod gemini;
mod claude;
mod textai;
mod textsel;
mod findfiles;
mod multibuffer;
mod findui;
mod ai;
mod aicloud;
mod aiask;
mod advisories;
mod aitriage;
mod aiview;
mod agent;
mod agentview;
mod aiglyph;
mod colorwheel;
mod i18n_agent;
mod dbhost;
mod app;
mod commands;
mod commitgen;
mod comppop;
mod diagview;
mod diagfilter;
mod diffview;
mod docker;
mod dockerview;
mod docpop;
mod editor;
#[allow(dead_code)]
mod folderview;
mod filemeta;
mod fonts;
mod git;
mod gitops;
mod shelf;
mod shelfview;
mod rebaseview;
mod guide;
#[cfg(target_os = "linux")]
mod handoff;
mod history;
mod httpview;
mod hexview;
mod historyview;
mod hunkview;
mod logview;
mod lsp;
mod terminal;
mod testrun;
mod mergeview;
mod i18n;
mod i18n_code;
mod i18n_docs;
mod i18n_debug;
mod i18n_git;
mod i18n_multi;
mod i18n_refactor;
mod i18n_split;
mod i18n_remote;
mod i18n_goto;
mod icons;
mod keymap;
mod lint;
mod tyd;
mod platform;
mod prof;
mod project;
mod projicon;
mod scripts;
mod zipedit;
mod search;
mod usagesearch;
#[cfg(test)]
mod torture;
#[cfg(test)]
mod nav_bench;
mod searchview;
mod codelayout;
mod settings;
mod settings_help;
mod smart;
mod snippets;
mod folderpick;
mod offdisk;
mod pagetpl;
mod sqlcheck;
mod sheet;
mod phpmsg;
mod phppaths;
mod jspolicy;
mod jssec;
mod pypolicy;
mod inspect;
mod runtime;
mod jsonedit;
mod inspectlist;
#[cfg(test)]
mod diagaudit;
mod magod;
#[cfg(test)]
mod mago_bench;
#[cfg(test)]
mod pyright_bench;
mod mdview;
#[cfg(target_os = "macos")]
mod macmenu;
#[cfg(target_os = "macos")]
mod macopen;
mod mediaview;
mod suppress;
mod sarif;
mod secaudit;
mod secauditview;
mod debug;
mod deploy;
mod deps;
/// vendor réduit à ce que le projet atteint : partagé avec tenet-mago.
#[path = "../../tenet-mago/src/reach.rs"]
mod reach;
mod remote;
mod remoteview;
mod deployview;
mod aboutview;
#[allow(dead_code)]
mod theme;
mod tools;
mod toolsview;
mod widgets;

use std::path::PathBuf;

/// mimalloc : au lancement, la lecture et l'assemblage de l'index (des centaines de milliers de
/// petites allocations, sur plusieurs fils) vont ~25 % plus vite qu'avec glibc.
#[cfg(not(test))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// Essais : le même mimalloc, qui compte les octets vivants pour le relevé de la mémoire.
#[cfg(test)]
#[global_allocator]
static GLOBAL: memcount::Counting = memcount::Counting;
#[cfg(test)]
mod memcount;

#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn mi_option_set(option: std::ffi::c_int, value: std::ffi::c_long);
}

/// mi_option_arena_eager_commit (4 dans mimalloc v3, la version de libmimalloc-sys par défaut) à 0 : sans engagement d'avance de ses
/// zones, mimalloc garde la mémoire résidente de glibc (sinon 75 Mo de plus). Réglé avant
/// toute allocation (la première zone est réservée avant `main`), comme le ferait la variable
/// MIMALLOC_ARENA_EAGER_COMMIT=0.
#[cfg(target_os = "linux")]
#[used]
#[unsafe(link_section = ".init_array")]
static MIMALLOC_OPTIONS: extern "C" fn() = {
    extern "C" fn set() {
        // SAFETY: réglage entier de mimalloc, sans allocation.
        unsafe { mi_option_set(4, 0) };
    }
    set
};

unsafe extern "C" {
    fn mi_malloc(size: usize) -> *mut std::ffi::c_void;
    fn mi_calloc(count: usize, size: usize) -> *mut std::ffi::c_void;
    fn mi_realloc(p: *mut std::ffi::c_void, size: usize) -> *mut std::ffi::c_void;
    fn mi_free(p: *mut std::ffi::c_void);
}

/// La bibliothèque C de tree-sitter alloue avec mimalloc comme le reste (sinon avec le malloc du
/// système : analyses à la frappe, indexation sur plusieurs fils). Appelé au tout début de
/// `main`, avant le premier analyseur : rien n'a encore été alloué par l'ancien allocateur.
/// (Les scanners des grammaires gardent leur malloc, pour ce qu'ils allouent et libèrent eux-mêmes.)
fn tree_sitter_allocator() {
    // SAFETY: fonctions de mimalloc compatibles avec malloc/calloc/realloc/free ; aucune
    // allocation de tree-sitter n'existe encore.
    unsafe {
        tree_sitter::set_allocator(Some(tree_sitter::Allocator { malloc: mi_malloc, calloc: mi_calloc, realloc: mi_realloc, free: mi_free }));
    }
}

/// Garde les tampons d'une image dans le tas (repris du module base de données) : sans cela, glibc mappe et
/// démappe les gros blocs de sommets à chaque image.
fn tune_allocator() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: deux réglages entiers de l'allocateur de glibc, qui prend son propre verrou.
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, 4 << 20);
        libc::mallopt(libc::M_TRIM_THRESHOLD, 8 << 20);
    }
}

fn main() -> eframe::Result {
    tree_sitter_allocator();
    tune_allocator();
    prof::startup("main");
    prof::startup_logger();
    if std::env::args().any(|a| a == "--version") {
        println!("tenet {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    crash_log();
    platform::complete_path();
    // macOS : les fichiers du Finder (« Ouvrir avec ») arrivent par un événement, pas en argument.
    #[cfg(target_os = "macos")]
    macopen::install();
    fonts::prefetch();
    // `setpriv` essayé tout de suite, à part : le premier enfant lié à Tenet (Mago résident,
    // llama-server) ne l'attend pas sur le fil de l'interface.
    #[cfg(target_os = "linux")]
    let _ = std::thread::Builder::new().name("setpriv".into()).spawn(|| platform::setpriv());
    // tenet [dossier | fichier] : un fichier ouvre son dossier comme projet. (macOS ajoute
    // « -psn_… » quand le Finder lance l'application : ignoré.)
    let arg = std::env::args().nth(1).filter(|a| !a.starts_with("-psn_")).map(PathBuf::from);
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    // Sans argument, lancé depuis le dossier personnel (menu, raccourci), la racine (Finder,
    // Dock) ou le dossier du programme (menu Démarrer) : le dernier projet.
    let exe_dir = std::env::current_exe().ok().and_then(|e| e.parent().map(PathBuf::from));
    let launcher = arg.is_none() && (Some(&cwd) == platform::home().as_ref() || cwd.parent().is_none() || Some(&cwd) == exe_dir.as_ref() || std::env::var_os("WINDIR").is_some_and(|w| cwd.starts_with(w)));
    let state = settings::State::load();
    let last = if launcher { state.recent_projects.iter().find(|p| p.is_dir()).cloned() } else { None };
    let target = arg.map(|p| if p.is_absolute() { p } else { cwd.join(p) }).or(last).unwrap_or(cwd.clone());
    let target = platform::canonical(&target);
    prof::startup("cible résolue");
    let app_id = std::env::var("TENET_APP_ID").unwrap_or_else(|_| "tenet".into());
    // Un fichier va dans le Tenet déjà ouvert, s'il y en a un (voir handoff.rs).
    #[cfg(target_os = "linux")]
    let sockets = handoff::dir(&app_id);
    #[cfg(target_os = "linux")]
    let launching = sockets.as_deref().filter(|_| target.is_file()).and_then(handoff::lock);
    #[cfg(target_os = "linux")]
    if target.is_file() && sockets.as_deref().is_some_and(|d| handoff::send(d, &target)) {
        return Ok(());
    }
    let (settings, mut message) = settings::Settings::load();
    prof::startup("réglages lus");
    i18n::set(&settings.language);
    // Un fichier ouvre son projet : le dossier git qui le contient, sinon son dossier.
    let (root, open) = if target.is_file() {
        let dir = target.parent().map(PathBuf::from).unwrap_or(cwd.clone());
        let project = dir.ancestors().find(|d| d.join(".git").exists()).map(PathBuf::from).unwrap_or(dir);
        (project, Some(target))
    } else if target.is_dir() {
        (target, None)
    } else {
        message = Some(format!("{} : introuvable", target.display()));
        (cwd, None)
    };
    #[cfg(target_os = "linux")]
    if let Some(d) = &sockets {
        handoff::listen(d, &root);
    }
    #[cfg(target_os = "linux")]
    drop(launching);
    // Tout de suite, avant la fenêtre : les fichiers de la session et l'index, sur d'autres fils.
    let early = app::Early::start(&root, open.as_deref(), &state, &settings);
    prof::startup("préparation anticipée lancée");
    let title = format!("Tenet — {}", root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
    let mut viewport = egui::ViewportBuilder::default().with_app_id(app_id).with_title(title).with_inner_size([1500.0, 940.0]).with_min_inner_size([700.0, 400.0]);
    // Sous Wayland, l'icône de la fenêtre est ignorée (elle vient du fichier .desktop, par
    // l'app_id) : inutile de décoder le PNG. X11, Windows et macOS la gardent.
    if !wayland() {
        viewport = viewport.with_icon(std::sync::Arc::new(eframe::icon_data::from_png_bytes(include_bytes!("../assets/tenet-256.png")).unwrap_or_default()));
    }
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    prof::startup("avant run_native");
    eframe::run_native(
        "tenet",
        options,
        Box::new(move |cc| {
            prof::startup("fenêtre et contexte GL prêts (créateur appelé)");
            #[cfg(target_os = "linux")]
            if let Some(w) = cc.winit_window() {
                handoff::set_window(&cc.egui_ctx, w);
            }
            fonts::install(&cc.egui_ctx, settings.code_font.as_deref(), settings.ui_font.as_deref());
            theme::set_palette(&settings.syntax_theme);
            textai::configure(&settings);
            emmet::configure(&settings);
            // Essais : TENET_SYNTAX=<palette> l'emporte au lancement.
            if let Ok(p) = std::env::var("TENET_SYNTAX") {
                theme::set_palette(&p);
            }
            prof::startup("polices installées");
            theme::apply_style(&cc.egui_ctx, settings.ui_font_size, settings.code_font_size);
            prof::startup("style appliqué");
            let app = app::App::new(&cc.egui_ctx, root, open, settings, state, early, message);
            prof::startup("App::new terminé");
            Ok(Box::new(app))
        }),
    )
}

/// Une panique (sur n'importe quel fil) est ajoutée à crash.log dans le dossier de données,
/// avec sa pile d'appels : lancé depuis le menu, Tenet n'a pas de sortie d'erreur visible.
fn crash_log() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let path = platform::data_dir().join("crash.log");
        let thread = std::thread::current().name().unwrap_or("?").to_string();
        let trace = std::backtrace::Backtrace::force_capture();
        let when = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let entry = format!("--- tenet {} · {when} (secondes Unix) · fil « {thread} »\n{info}\n{trace}\n", env!("CARGO_PKG_VERSION"));
        let _ = std::fs::create_dir_all(platform::data_dir());
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            use std::io::Write;
            let _ = f.write_all(entry.as_bytes());
        }
        default(info);
    }));
}

/// La fenêtre sera-t-elle une fenêtre Wayland ? Même choix que winit : Wayland dès que
/// WAYLAND_DISPLAY ou WAYLAND_SOCKET est défini (non vide), sinon X11.
fn wayland() -> bool {
    cfg!(all(unix, not(target_os = "macos"))) && ["WAYLAND_DISPLAY", "WAYLAND_SOCKET"].iter().any(|v| std::env::var_os(v).is_some_and(|x| !x.is_empty()))
}
