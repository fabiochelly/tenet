//! Linux : `tenet fichier` (gestionnaire de fichiers, terminal) ouvre un onglet dans le Tenet
//! déjà lancé au lieu d'une nouvelle fenêtre. Chaque Tenet écoute sur une socket de
//! $XDG_RUNTIME_DIR/<app_id>/ ; un lancement avec un fichier le confie au Tenet dont le projet
//! contient ce fichier, sinon au dernier utilisé, puis se termine. Sans argument ou avec un
//! dossier, Tenet ouvre toujours sa propre fenêtre.
//!
//! Une connexion, une demande, terminée par la fermeture de l'écriture : `i` répond l'heure du
//! dernier focus (8 octets) suivie de la racine du projet ; `o` + chemin met le fichier dans la
//! file que l'application vide à chaque image ([`take`]) et répond `k`.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Un Tenet figé (arrêté, débogué) ne retient pas le lancement plus longtemps.
const TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Default)]
struct Shared {
    root: PathBuf,
    /// Dernière prise de focus, en nanosecondes Unix.
    focused_at: u64,
    pending: Vec<PathBuf>,
    /// Posés une fois la fenêtre créée.
    window: Option<(egui::Context, Arc<winit::window::Window>)>,
}

static SHARED: Mutex<Option<Shared>> = Mutex::new(None);

fn shared() -> MutexGuard<'static, Option<Shared>> {
    SHARED.lock().unwrap_or_else(|e| e.into_inner())
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64)
}

/// Le dossier des sockets ; un autre TENET_APP_ID (essais) ne se mêle pas aux vrais Tenet.
pub fn dir(app_id: &str) -> Option<PathBuf> {
    let base = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|p| p.is_absolute())?;
    let dir = base.join(app_id);
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// Un seul lancement avec fichier à la fois, jusqu'à ce qu'il écoute : plusieurs fichiers ouverts
/// d'un coup (un processus chacun) arrivent dans la même fenêtre.
pub fn lock(dir: &Path) -> Option<File> {
    let f = File::create(dir.join("lock")).ok()?;
    f.lock().ok()?;
    Some(f)
}

/// Confie `file` à un Tenet déjà lancé ; faux s'il n'y en a pas (ou qu'aucun ne répond).
pub fn send(dir: &Path, file: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else { return false };
    let mut found: Vec<(PathBuf, u64, PathBuf)> = Vec::new();
    for sock in entries.flatten().map(|e| e.path()).filter(|p| p.extension() == Some(OsStr::new("sock"))) {
        match ask(&sock, b"i") {
            Ok(r) if r.len() >= 8 => {
                let (at, root) = r.split_at(8);
                found.push((PathBuf::from(OsStr::from_bytes(root)), u64::from_le_bytes(at.try_into().unwrap_or_default()), sock));
            }
            // Plus personne n'écoute : la socket d'un Tenet fermé.
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
                let _ = std::fs::remove_file(&sock);
            }
            _ => {}
        }
    }
    found.sort_by_key(|(root, at, _)| std::cmp::Reverse(rank(root, *at, file)));
    let request = [b"o", file.as_os_str().as_bytes()].concat();
    found.iter().any(|(_, _, sock)| ask(sock, &request).is_ok_and(|r| r == b"k"))
}

/// Le projet qui contient le fichier d'abord (le plus profond), puis le dernier utilisé.
fn rank(root: &Path, focused_at: u64, file: &Path) -> (usize, u64) {
    (if file.starts_with(root) { root.components().count() } else { 0 }, focused_at)
}

fn ask(sock: &Path, request: &[u8]) -> io::Result<Vec<u8>> {
    let mut s = UnixStream::connect(sock)?;
    s.set_read_timeout(Some(TIMEOUT))?;
    s.set_write_timeout(Some(TIMEOUT))?;
    s.write_all(request)?;
    s.shutdown(Shutdown::Write)?;
    let mut reply = Vec::new();
    s.read_to_end(&mut reply)?;
    Ok(reply)
}

/// Écoute les prochains lancements, sur un fil à part.
pub fn listen(dir: &Path, root: &Path) {
    *shared() = Some(Shared { root: root.to_path_buf(), focused_at: now(), ..Default::default() });
    let sock = dir.join(format!("{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&sock);
    let Ok(listener) = UnixListener::bind(&sock) else { return };
    let _ = std::thread::Builder::new().name("handoff".into()).spawn(move || {
        for s in listener.incoming().flatten() {
            let _ = serve(s);
        }
    });
}

fn serve(mut s: UnixStream) -> io::Result<()> {
    s.set_read_timeout(Some(TIMEOUT))?;
    s.set_write_timeout(Some(TIMEOUT))?;
    let mut request = Vec::new();
    s.read_to_end(&mut request)?;
    match request.split_first() {
        Some((b'i', _)) => {
            let reply = shared().as_ref().map(|sh| [&sh.focused_at.to_le_bytes()[..], sh.root.as_os_str().as_bytes()].concat());
            s.write_all(&reply.unwrap_or_default())
        }
        Some((b'o', path)) if !path.is_empty() => {
            let window = {
                let mut guard = shared();
                let Some(sh) = guard.as_mut() else { return Ok(()) };
                sh.pending.push(PathBuf::from(OsStr::from_bytes(path)));
                sh.window.clone()
            };
            // La réponse d'abord : le lancement n'attend pas le compositeur.
            let replied = s.write_all(b"k");
            drop(s);
            if let Some((ctx, window)) = window {
                raise(&window);
                ctx.request_repaint();
            }
            replied
        }
        _ => Ok(()),
    }
}

/// La fenêtre au premier plan. D'ici et non depuis l'interface : sur un espace de travail caché,
/// Wayland ne demande plus d'image et l'interface dort jusqu'à ce que la fenêtre revienne.
fn raise(window: &winit::window::Window) {
    if window.has_focus() {
        return;
    }
    if hyprland_focus().is_some() {
        return;
    }
    // X11 ; sans effet sous Wayland, où la demande d'attention passe par xdg-activation (le
    // compositeur donne le focus, ou signale la fenêtre).
    window.focus_window();
    window.request_user_attention(Some(winit::window::UserAttentionType::Informational));
}

/// Hyprland ne fait que signaler (« urgent ») une fenêtre qui demande l'attention sans avoir le
/// focus : on lui demande le focus par sa socket, ce qui bascule aussi sur son espace de travail.
/// None : pas Hyprland, ou demande refusée.
fn hyprland_focus() -> Option<()> {
    let signature = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?;
    let sock = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join("hypr").join(signature).join(".socket.sock");
    let pid = std::process::id();
    // La syntaxe d'une configuration en Lua, puis l'ancienne.
    [format!("dispatch hl.dsp.focus({{ window = \"pid:{pid}\" }})"), format!("dispatch focuswindow pid:{pid}")].iter().find_map(|c| hyprland(&sock, c).ok().filter(|r| r == b"ok").map(|_| ()))
}

fn hyprland(sock: &Path, command: &str) -> io::Result<Vec<u8>> {
    let mut s = UnixStream::connect(sock)?;
    s.set_read_timeout(Some(TIMEOUT))?;
    s.set_write_timeout(Some(TIMEOUT))?;
    s.write_all(command.as_bytes())?;
    let mut reply = Vec::new();
    s.read_to_end(&mut reply)?;
    Ok(reply)
}

/// La fenêtre est créée : à ramener et à réveiller quand un fichier arrive.
pub fn set_window(ctx: &egui::Context, window: &Arc<winit::window::Window>) {
    if let Some(sh) = shared().as_mut() {
        sh.window = Some((ctx.clone(), window.clone()));
    }
}

/// La fenêtre vient de prendre le focus.
pub fn focused() {
    if let Some(sh) = shared().as_mut() {
        sh.focused_at = now();
    }
}

/// Le projet a changé.
pub fn set_root(root: &Path) {
    if let Some(sh) = shared().as_mut() {
        sh.root = root.to_path_buf();
    }
}

/// Les fichiers reçus depuis le dernier appel.
pub fn take() -> Vec<PathBuf> {
    shared().as_mut().map(|sh| std::mem::take(&mut sh.pending)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rank_prefers_containing_project_then_last_used() {
        let file = Path::new("/w/a/sub/x.php");
        let (inner, outer, other) = (rank(Path::new("/w/a/sub"), 1, file), rank(Path::new("/w/a"), 2, file), rank(Path::new("/w/b"), 9, file));
        assert!(inner > outer && outer > other);
        assert!(rank(Path::new("/w/c"), 3, file) < other);
    }

    /// Un vrai aller-retour : personne, une socket morte, puis un Tenet qui écoute.
    #[test]
    fn file_reaches_running_instance() {
        let dir = std::env::temp_dir().join(format!("tenet-handoff-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = Path::new("/w/a/été 1.php");
        assert!(!send(&dir, file));
        let dead = dir.join("1.sock");
        drop(UnixListener::bind(&dead).unwrap());
        assert!(!send(&dir, file));
        assert!(!dead.exists());
        listen(&dir, Path::new("/w/b"));
        assert!(send(&dir, file));
        assert_eq!(take(), [file]);
        assert!(take().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
