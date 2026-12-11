//! macOS : les fichiers ouverts depuis le Finder (« Ouvrir avec », double-clic, dépôt sur
//! l'icône du Dock). Ils n'arrivent pas en argument mais par un événement Apple « odoc », qu'aucun
//! délégué de winit ne traite : AppKit répondait alors « Tenet ne peut pas ouvrir les fichiers
//! au format … ». Le gestionnaire est installé quand l'application va finir son lancement
//! (avant, AppKit installerait les siens par-dessus), et il reçoit aussi le fichier du lancement.
//! Les chemins attendent dans une file que l'application vide à chaque image ([`take`]).

use std::path::PathBuf;
use std::sync::Mutex;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{MainThreadOnly, define_class, msg_send, sel};
use objc2_foundation::{MainThreadMarker, NSAppleEventDescriptor, NSAppleEventManager, NSNotification, NSNotificationCenter, NSString};

/// Les chemins reçus, pas encore ouverts ; et le contexte à réveiller quand il en arrive.
static OPENED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static WAKE: Mutex<Option<egui::Context>> = Mutex::new(None);

/// 'aevt', 'odoc', '----' : la classe des événements de base, « ouvrir des documents », et
/// l'objet direct (la liste des fichiers).
const K_CORE_EVENT_CLASS: u32 = u32::from_be_bytes(*b"aevt");
const K_AE_OPEN_DOCUMENTS: u32 = u32::from_be_bytes(*b"odoc");
const KEY_DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "TenetOpenHandler"]
    struct Handler;

    impl Handler {
        /// NSApplicationWillFinishLaunchingNotification : on prend la main sur « odoc ».
        #[unsafe(method(willFinishLaunching:))]
        fn will_finish_launching(&self, _note: &NSNotification) {
            let manager = NSAppleEventManager::sharedAppleEventManager();
            // SAFETY : `self` répond au sélecteur donné (méthode ci-dessous), et vit jusqu'à la
            // fin du programme (oublié dans `install`).
            // (Appel direct : la méthode générée demande la fonctionnalité objc2-core-services.)
            unsafe {
                let _: () = msg_send![&*manager, setEventHandler: self, andSelector: sel!(handleOpen:withReply:), forEventClass: K_CORE_EVENT_CLASS, andEventID: K_AE_OPEN_DOCUMENTS];
            }
        }

        #[unsafe(method(handleOpen:withReply:))]
        fn handle_open(&self, event: &NSAppleEventDescriptor, _reply: &NSAppleEventDescriptor) {
            // SAFETY : méthodes de NSAppleEventDescriptor, types conformes à leur déclaration.
            let list: Option<Retained<NSAppleEventDescriptor>> = unsafe { msg_send![event, paramDescriptorForKeyword: KEY_DIRECT_OBJECT] };
            let Some(list) = list else { return };
            let mut paths = Vec::new();
            // Une liste (indices à partir de 1) ; un seul fichier peut aussi venir seul.
            let n: isize = unsafe { msg_send![&*list, numberOfItems] };
            let items: Vec<Retained<NSAppleEventDescriptor>> = if n > 0 { (1..=n).filter_map(|i| unsafe { msg_send![&*list, descriptorAtIndex: i] }).collect() } else { vec![list] };
            for item in items {
                let url: Option<Retained<objc2_foundation::NSURL>> = unsafe { msg_send![&*item, fileURLValue] };
                if let Some(path) = url.and_then(|u| u.path()) {
                    paths.push(PathBuf::from(path.to_string()));
                }
            }
            if paths.is_empty() {
                return;
            }
            OPENED.lock().unwrap_or_else(|e| e.into_inner()).extend(paths);
            if let Some(ctx) = WAKE.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                ctx.request_repaint();
            }
        }
    }
);

/// À appeler dans `main`, avant la création de l'application (eframe).
pub fn install() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let handler: Retained<Handler> = unsafe { msg_send![Handler::alloc(mtm), init] };
    let name = NSString::from_str("NSApplicationWillFinishLaunchingNotification");
    // SAFETY : `handler` répond à `willFinishLaunching:` et n'est jamais libéré.
    unsafe {
        NSNotificationCenter::defaultCenter().addObserver_selector_name_object(&handler, sel!(willFinishLaunching:), Some(&name), None::<&AnyObject>);
    }
    std::mem::forget(handler);
}

/// Le contexte à réveiller quand des fichiers arrivent.
pub fn set_context(ctx: &egui::Context) {
    *WAKE.lock().unwrap_or_else(|e| e.into_inner()) = Some(ctx.clone());
}

/// Les fichiers reçus depuis le dernier appel.
pub fn take() -> Vec<PathBuf> {
    std::mem::take(&mut *OPENED.lock().unwrap_or_else(|e| e.into_inner()))
}
