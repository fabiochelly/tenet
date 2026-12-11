//! macOS : la barre des menus du système, en haut de l'écran, à la place du menu principal
//! dessiné dans la fenêtre (le bouton ☰ de la barre du haut n'y est pas affiché).
//!
//! - Le menu « Tenet » suit l'usage : À propos, Réglages… (⌘,), Services, Masquer (⌘H), Masquer
//!   les autres (⌥⌘H), Tout afficher, Quitter (⌘Q, par la commande de Tenet : les fichiers non
//!   enregistrés sont traités comme d'habitude). Puis les menus de `commands::MENUS` (sans
//!   À propos, Réglages ni Quitter : `commands::mac_menus`), le menu Fenêtre (⌘M) et Aide.
//! - Les raccourcis affichés sont ceux de keymap.json, mais c'est egui qui les traite, comme sous
//!   Linux et Windows : selon ce qui a le clavier (terminal, champ de texte, éditeur, onglet de
//!   données, bases de données…), une même touche ne fait pas la même chose. Les menus de Tenet
//!   répondent donc « non » quand AppKit leur demande s'ils ont l'équivalent clavier d'une touche
//!   (`menuHasKeyEquivalent:…`) : elle suit son chemin habituel jusqu'à la fenêtre (winit, puis
//!   egui), et rien n'est exécuté deux fois. Si AppKit déclenchait malgré tout un article par sa
//!   touche, la touche est renvoyée à la fenêtre au lieu de lancer la commande. Seuls les
//!   raccourcis du système (menus Tenet et Fenêtre) sont traités par AppKit ; une commande de
//!   Tenet sur l'une de ces touches (⌘H, ⌘Q…) ne l'affiche pas, puisqu'elle ne la reçoit pas.
//! - Un clic sur un article met sa commande dans une file que l'application vide à chaque image
//!   ([`take`]), et réveille egui. Couper, Copier, Coller, Annuler, Rétablir et Tout sélectionner
//!   deviennent les événements qu'egui recevrait du clavier ([`input_events`]) : ils agissent sur
//!   ce qui a le focus (champ de recherche, terminal, éditeur…), comme leurs touches.
//! - Les menus sont construits à la première image (après le menu par défaut de winit, qu'ils
//!   remplacent) et reconstruits quand la langue ou les raccourcis changent ; les coches et les
//!   projets récents sont mis à jour quand ils changent ([`sync`], à chaque image).

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use egui::Key;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{NSApplication, NSEvent, NSEventModifierFlags, NSEventType, NSMenu, NSMenuDelegate, NSMenuItem};
use objc2_foundation::{MainThreadMarker, NSString};

use crate::commands::{self, Cmd, ENTRIES};
use crate::i18n::t;
use crate::keymap::{Chord, Keymap};

/// Ce qu'un article des menus demande à l'application.
pub enum Action {
    Run(Cmd),
    /// Un projet récent.
    Project(PathBuf),
}

static QUEUE: Mutex<Vec<Action>> = Mutex::new(Vec::new());
static WAKE: Mutex<Option<egui::Context>> = Mutex::new(None);

thread_local! {
    /// Les menus construits (fil principal seulement).
    static BUILT: RefCell<Option<Built>> = const { RefCell::new(None) };
    /// Une touche est en train d'être renvoyée à la fenêtre (voir `forward_key`).
    static FORWARDING: Cell<bool> = const { Cell::new(false) };
}

fn post(a: Action) {
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).push(a);
    if let Some(ctx) = WAKE.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        ctx.request_repaint();
    }
}

/// La commande d'un article : son tag est l'indice de la commande dans `ENTRIES`.
fn item_cmd(item: &NSMenuItem) -> Option<Cmd> {
    usize::try_from(item.tag()).ok().and_then(|i| ENTRIES.get(i)).map(|e| e.cmd)
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "TenetMenuTarget"]
    struct Target;

    impl Target {
        /// Un article des menus de Tenet.
        #[unsafe(method(runCommand:))]
        fn run_command(&self, item: &NSMenuItem) {
            let Some(cmd) = item_cmd(item) else { return };
            if forward_key(MainThreadMarker::from(self), item) {
                return;
            }
            post(Action::Run(cmd));
        }

        /// Un article du menu Tenet (À propos, Réglages, Quitter) : ses touches sont à AppKit.
        #[unsafe(method(runAppCommand:))]
        fn run_app_command(&self, item: &NSMenuItem) {
            if let Some(cmd) = item_cmd(item) {
                post(Action::Run(cmd));
            }
        }

        /// Un projet récent (tag : son rang dans la liste affichée).
        #[unsafe(method(openRecent:))]
        fn open_recent(&self, item: &NSMenuItem) {
            let Ok(i) = usize::try_from(item.tag()) else { return };
            let path = BUILT.with(|b| b.try_borrow().ok().and_then(|b| b.as_ref()?.recent.get(i).cloned()));
            if let Some(p) = path {
                post(Action::Project(p));
            }
        }

        /// NSMenuDelegate : les menus de Tenet n'ont aucun équivalent clavier pour AppKit ; la
        /// touche va à la fenêtre, et egui la traite selon le focus.
        #[unsafe(method(menuHasKeyEquivalent:forEvent:target:action:))]
        fn menu_has_key_equivalent(&self, _menu: &NSMenu, _event: &NSEvent, _target: *mut c_void, _action: *mut c_void) -> bool {
            false
        }
    }

    unsafe impl NSObjectProtocol for Target {}

    unsafe impl NSMenuDelegate for Target {}
);

/// L'article a-t-il été déclenché par sa touche (AppKit n'aurait pas tenu compte de
/// `menuHasKeyEquivalent:…`) ? La touche est alors renvoyée à la fenêtre, pour egui, au lieu de
/// lancer la commande hors de son contexte. Vrai si c'est fait.
fn forward_key(mtm: MainThreadMarker, item: &NSMenuItem) -> bool {
    let app = NSApplication::sharedApplication(mtm);
    let Some(event) = app.currentEvent() else { return false };
    if event.r#type() != NSEventType::KeyDown || FORWARDING.get() {
        return false;
    }
    let key = item.keyEquivalent().to_string();
    if key.is_empty() {
        return false;
    }
    let mask = NSEventModifierFlags::Command | NSEventModifierFlags::Option | NSEventModifierFlags::Shift | NSEventModifierFlags::Control;
    let mods = event.modifierFlags() & mask;
    if mods != item.keyEquivalentModifierMask() & mask {
        return false;
    }
    // Sans ⌘, une touche peut aussi servir à parcourir le menu ouvert (flèches, Entrée) : seule
    // la touche même de l'article compte alors.
    let chars = event.charactersIgnoringModifiers().map(|s| s.to_string().to_lowercase()).unwrap_or_default();
    if chars != key.to_lowercase() && !mods.contains(NSEventModifierFlags::Command) {
        return false;
    }
    let Some(window) = app.keyWindow() else { return false };
    FORWARDING.set(true);
    window.sendEvent(&event);
    FORWARDING.set(false);
    true
}

struct Built {
    target: Retained<Target>,
    lang: crate::i18n::Lang,
    /// Les raccourcis d'après lesquels les menus ont été construits (gardés : comparés par
    /// adresse, sans risque qu'une autre table la reprenne).
    keymap: Arc<Keymap>,
    /// Les articles des commandes (une commande peut être dans deux menus).
    items: Vec<(Cmd, Retained<NSMenuItem>)>,
    /// Les coches affichées.
    checked: Vec<(Cmd, bool)>,
    recent_item: Retained<NSMenuItem>,
    recent_menu: Retained<NSMenu>,
    recent: Vec<PathBuf>,
}

/// À chaque image (fil principal) : construit les menus la première fois, les reconstruit si la
/// langue ou les raccourcis ont changé, et met à jour les coches et les projets récents.
/// `checked` : l'état des commandes à cocher ; `recent` : les projets récents (sans le projet
/// ouvert).
pub fn sync(ctx: &egui::Context, checked: &[(Cmd, bool)], recent: &[&PathBuf]) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    BUILT.with(|b| {
        let Ok(mut b) = b.try_borrow_mut() else { return };
        let keymap = crate::keymap::current();
        let lang = crate::i18n::lang();
        if b.as_ref().is_none_or(|b| b.lang != lang || !Arc::ptr_eq(&b.keymap, &keymap)) {
            *WAKE.lock().unwrap_or_else(|e| e.into_inner()) = Some(ctx.clone());
            let target = match b.take() {
                Some(old) => old.target,
                // SAFETY : `init` de NSObject, sans argument.
                None => unsafe { msg_send![Target::alloc(mtm), init] },
            };
            *b = Some(build(mtm, target, keymap, lang));
        }
        let Some(b) = b.as_mut() else { return };
        if b.recent.len() != recent.len() || b.recent.iter().zip(recent).any(|(a, r)| a != *r) {
            fill_recent(mtm, b, recent);
        }
        if b.checked != checked {
            for &(cmd, on) in checked {
                for (_, item) in b.items.iter().filter(|(c, _)| *c == cmd) {
                    set_state(item, on);
                }
            }
            b.checked = checked.to_vec();
        }
    });
}

/// Les commandes choisies dans les menus depuis le dernier appel (sauf celles qu'[`input_events`]
/// a déjà prises).
pub fn take() -> Vec<Action> {
    std::mem::take(&mut *QUEUE.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Avant chaque image (`raw_input_hook`) : Couper, Copier, Coller, Annuler, Rétablir et Tout
/// sélectionner, choisis dans les menus, en événements egui, ceux que donnerait le clavier (les
/// touches de keymap.json pour les trois derniers). Les autres commandes restent dans la file.
pub fn input_events() -> Vec<egui::Event> {
    let actions = take();
    if actions.is_empty() {
        return Vec::new();
    }
    let keymap = crate::keymap::current();
    let mut out = Vec::new();
    let mut rest = Vec::new();
    for a in actions {
        match a {
            Action::Run(Cmd::Copy) => out.push(egui::Event::Copy),
            Action::Run(Cmd::Cut) => out.push(egui::Event::Cut),
            Action::Run(Cmd::Paste) => {
                if let Some(text) = crate::platform::clipboard_text().map(|s| s.replace("\r\n", "\n")).filter(|s| !s.is_empty()) {
                    out.push(egui::Event::Paste(text));
                }
            }
            Action::Run(cmd @ (Cmd::Undo | Cmd::Redo | Cmd::SelectAll)) if !keymap.chords(cmd).is_empty() => {
                let c = keymap.chords(cmd)[0];
                let modifiers = egui::Modifiers { alt: c.alt, shift: c.shift, ctrl: false, mac_cmd: c.ctrl, command: c.ctrl };
                for pressed in [true, false] {
                    out.push(egui::Event::Key { key: c.key, physical_key: None, pressed, repeat: false, modifiers });
                }
            }
            a => rest.push(a),
        }
    }
    if !rest.is_empty() {
        let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        rest.append(&mut q);
        *q = rest;
    }
    out
}

fn ns(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

fn item(mtm: MainThreadMarker, title: &str, action: Option<Sel>, key: &str, mods: NSEventModifierFlags) -> Retained<NSMenuItem> {
    // SAFETY : un article neuf ; l'action est un sélecteur qui prend l'expéditeur.
    let item = unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(mtm), &ns(title), action, &ns(key)) };
    item.setKeyEquivalentModifierMask(mods);
    item
}

/// Un article qui appelle `action` sur la cible de Tenet, pour la commande `cmd`.
fn target_item(mtm: MainThreadMarker, target: &Target, title: &str, action: Sel, cmd: Cmd, key: &str, mods: NSEventModifierFlags) -> Retained<NSMenuItem> {
    let it = item(mtm, title, Some(action), key, mods);
    // SAFETY : la cible répond à l'action (méthodes de `Target`) et vit autant que les menus.
    unsafe { it.setTarget(Some(target)) };
    it.setTag(ENTRIES.iter().position(|e| e.cmd == cmd).map_or(-1, |i| i as isize));
    it
}

fn set_state(item: &NSMenuItem, on: bool) {
    // NSControlStateValueOn / Off (appel direct : la méthode générée demande la fonctionnalité NSCell).
    let state: isize = if on { 1 } else { 0 };
    // SAFETY : `setState:` prend un NSInteger.
    unsafe {
        let _: () = msg_send![item, setState: state];
    }
}

/// Un menu de la barre, sous le titre donné.
fn add_menu(mtm: MainThreadMarker, bar: &NSMenu, title: &str) -> Retained<NSMenu> {
    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns(title));
    let top = item(mtm, title, None, "", NSEventModifierFlags::empty());
    top.setSubmenu(Some(&menu));
    bar.addItem(&top);
    menu
}

/// Les touches réservées au système (menus Tenet et Fenêtre) : ⌘H, ⌥⌘H, ⌘M, ⌘Q, ⌘,.
fn reserved(c: &Chord) -> bool {
    c.ctrl && !c.shift && (matches!(c.key, Key::H) || !c.alt && matches!(c.key, Key::M | Key::Q | Key::Comma))
}

/// L'équivalent clavier d'une combinaison, pour NSMenuItem : le caractère (les touches de
/// fonction ont les leurs, dans la zone privée d'Unicode) et les modificateurs (« Ctrl » de Tenet
/// est ⌘ sous macOS).
fn key_equivalent(c: &Chord) -> Option<(String, NSEventModifierFlags)> {
    let fkey = |n: u32| char::from_u32(0xF704 + n - 1).map(String::from);
    let s = match c.key {
        Key::ArrowUp => char::from_u32(0xF700).map(String::from),
        Key::ArrowDown => char::from_u32(0xF701).map(String::from),
        Key::ArrowLeft => char::from_u32(0xF702).map(String::from),
        Key::ArrowRight => char::from_u32(0xF703).map(String::from),
        Key::Insert => char::from_u32(0xF727).map(String::from),
        Key::Delete => char::from_u32(0xF728).map(String::from),
        Key::Home => char::from_u32(0xF729).map(String::from),
        Key::End => char::from_u32(0xF72B).map(String::from),
        Key::PageUp => char::from_u32(0xF72C).map(String::from),
        Key::PageDown => char::from_u32(0xF72D).map(String::from),
        Key::Enter => Some("\r".into()),
        Key::Tab => Some("\t".into()),
        Key::Space => Some(" ".into()),
        Key::Escape => Some("\u{1b}".into()),
        Key::Backspace => Some("\u{8}".into()),
        Key::F1 => fkey(1),
        Key::F2 => fkey(2),
        Key::F3 => fkey(3),
        Key::F4 => fkey(4),
        Key::F5 => fkey(5),
        Key::F6 => fkey(6),
        Key::F7 => fkey(7),
        Key::F8 => fkey(8),
        Key::F9 => fkey(9),
        Key::F10 => fkey(10),
        Key::F11 => fkey(11),
        Key::F12 => fkey(12),
        Key::F13 => fkey(13),
        Key::F14 => fkey(14),
        Key::F15 => fkey(15),
        Key::F16 => fkey(16),
        Key::F17 => fkey(17),
        Key::F18 => fkey(18),
        Key::F19 => fkey(19),
        Key::F20 => fkey(20),
        k => {
            // Lettres (en minuscule : Maj passe par les modificateurs), chiffres, ponctuation.
            let name = k.symbol_or_name();
            let mut chars = name.chars();
            match (chars.next(), chars.next()) {
                (Some(ch), None) => Some(ch.to_lowercase().collect()),
                _ => None,
            }
        }
    }?;
    let mut mods = NSEventModifierFlags::empty();
    for (on, flag) in [(c.ctrl, NSEventModifierFlags::Command), (c.alt, NSEventModifierFlags::Option), (c.shift, NSEventModifierFlags::Shift)] {
        if on {
            mods |= flag;
        }
    }
    Some((s, mods))
}

/// L'article d'une commande de Tenet, avec le premier de ses raccourcis en vigueur.
fn command_item(mtm: MainThreadMarker, target: &Target, cmd: Cmd, keymap: &Keymap) -> Retained<NSMenuItem> {
    let (key, mods) = keymap.chords(cmd).iter().filter(|c| !reserved(c)).find_map(key_equivalent).unwrap_or_else(|| (String::new(), NSEventModifierFlags::empty()));
    target_item(mtm, target, commands::entry(cmd).label(), sel!(runCommand:), cmd, &key, mods)
}

fn build(mtm: MainThreadMarker, target: Retained<Target>, keymap: Arc<Keymap>, lang: crate::i18n::Lang) -> Built {
    use NSEventModifierFlags as M;
    let app = NSApplication::sharedApplication(mtm);
    let bar = NSMenu::new(mtm);
    let sep = || NSMenuItem::separatorItem(mtm);
    let delegate = ProtocolObject::<dyn NSMenuDelegate>::from_ref(&*target);

    // Le menu de l'application (son titre affiché est le nom de l'application).
    let app_menu = add_menu(mtm, &bar, "Tenet");
    app_menu.addItem(&target_item(mtm, &target, t("À propos de Tenet"), sel!(runAppCommand:), Cmd::About, "", M::empty()));
    app_menu.addItem(&sep());
    app_menu.addItem(&target_item(mtm, &target, t("Réglages…"), sel!(runAppCommand:), Cmd::Settings, ",", M::Command));
    app_menu.addItem(&sep());
    let services = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns(t("Services")));
    let services_item = item(mtm, t("Services"), None, "", M::empty());
    services_item.setSubmenu(Some(&services));
    app_menu.addItem(&services_item);
    app_menu.addItem(&sep());
    app_menu.addItem(&item(mtm, t("Masquer Tenet"), Some(sel!(hide:)), "h", M::Command));
    app_menu.addItem(&item(mtm, t("Masquer les autres"), Some(sel!(hideOtherApplications:)), "h", M::Command | M::Option));
    app_menu.addItem(&item(mtm, t("Tout afficher§applications"), Some(sel!(unhideAllApplications:)), "", M::empty()));
    app_menu.addItem(&sep());
    app_menu.addItem(&target_item(mtm, &target, t("Quitter Tenet"), sel!(runAppCommand:), Cmd::Quit, "q", M::Command));

    let mut items = Vec::new();
    let mut recent = None;
    let mut window_menu = None;
    let mut help_menu = None;
    let add_window_menu = |window_menu: &mut Option<Retained<NSMenu>>| {
        let menu = add_menu(mtm, &bar, t("Fenêtre"));
        menu.addItem(&item(mtm, t("Placer dans le Dock"), Some(sel!(performMiniaturize:)), "m", M::Command));
        menu.addItem(&item(mtm, t("Réduire/agrandir"), Some(sel!(performZoom:)), "", M::empty()));
        menu.addItem(&sep());
        menu.addItem(&item(mtm, t("Tout ramener au premier plan"), Some(sel!(arrangeInFront:)), "", M::empty()));
        *window_menu = Some(menu);
    };
    for (title, list) in commands::mac_menus() {
        if title == "Aide" {
            add_window_menu(&mut window_menu);
        }
        let menu = add_menu(mtm, &bar, t(title));
        menu.setDelegate(Some(delegate));
        menu.setAutoenablesItems(false);
        for it in list {
            let Some(cmd) = it else {
                menu.addItem(&sep());
                continue;
            };
            let ci = command_item(mtm, &target, cmd, &keymap);
            menu.addItem(&ci);
            items.push((cmd, ci));
            // Les projets récents, sous « Ouvrir un projet… », comme dans le menu principal.
            if cmd == Cmd::OpenProject && recent.is_none() {
                let sub = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns(t("Projets récents")));
                sub.setDelegate(Some(delegate));
                sub.setAutoenablesItems(false);
                let ri = item(mtm, t("Projets récents"), None, "", M::empty());
                ri.setSubmenu(Some(&sub));
                ri.setEnabled(false);
                menu.addItem(&ri);
                recent = Some((ri, sub));
            }
        }
        if title == "Aide" {
            help_menu = Some(menu);
        }
    }
    if window_menu.is_none() {
        add_window_menu(&mut window_menu);
    }
    let (recent_item, recent_menu) = recent.unwrap_or_else(|| (item(mtm, "", None, "", M::empty()), NSMenu::new(mtm)));

    app.setMainMenu(Some(&bar));
    app.setServicesMenu(Some(&services));
    app.setWindowsMenu(window_menu.as_deref());
    app.setHelpMenu(help_menu.as_deref());
    Built { target, lang, keymap, items, checked: Vec::new(), recent_item, recent_menu, recent: Vec::new() }
}

/// Les projets récents : leur nom (et leur dossier, si deux ont le même) ; le chemin en bulle.
fn fill_recent(mtm: MainThreadMarker, b: &mut Built, recent: &[&PathBuf]) {
    b.recent_menu.removeAllItems();
    let name = |p: &PathBuf| p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
    for (i, p) in recent.iter().enumerate() {
        let n = name(p);
        let title = if recent.iter().filter(|o| name(o) == n).count() > 1 {
            format!("{n} — {}", p.parent().map(|d| d.display().to_string()).unwrap_or_default())
        } else {
            n
        };
        let it = item(mtm, &title, Some(sel!(openRecent:)), "", NSEventModifierFlags::empty());
        // SAFETY : la cible répond à `openRecent:` et vit autant que les menus.
        unsafe { it.setTarget(Some(&b.target)) };
        it.setTag(i as isize);
        it.setToolTip(Some(&ns(&p.display().to_string())));
        b.recent_menu.addItem(&it);
    }
    b.recent_item.setEnabled(!recent.is_empty());
    b.recent = recent.iter().map(|p| (*p).clone()).collect();
}
