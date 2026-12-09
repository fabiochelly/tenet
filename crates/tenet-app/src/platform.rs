//! Ce qui dépend du système. Linux est la plateforme de référence : son chemin reste le plus
//! direct (variables XDG, zenity, wl-paste, fontconfig) ; Windows et macOS ont des équivalents
//! simples, compilés seulement chez eux.

use std::path::PathBuf;

/// Le dossier personnel.
pub fn home() -> Option<PathBuf> {
    #[cfg(windows)]
    let h = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    #[cfg(not(windows))]
    let h = std::env::var_os("HOME");
    h.map(PathBuf::from).filter(|p| !p.as_os_str().is_empty())
}

/// Où ranger les réglages : ~/.config (XDG) sous Linux.
pub fn config_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    return home().map(|h| h.join("Library/Application Support"));
    #[cfg(windows)]
    return std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(not(any(windows, target_os = "macos")))]
    return std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| home().map(|h| h.join(".config")));
}

/// Où ranger l'état (projets récents…) : ~/.local/state (XDG) sous Linux.
pub fn state_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    return home().map(|h| h.join("Library/Application Support"));
    #[cfg(windows)]
    return std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(not(any(windows, target_os = "macos")))]
    return std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).or_else(|| home().map(|h| h.join(".local/state")));
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DialogKind {
    OpenFile,
    SaveAs,
    OpenProject,
}

/// Le chemin choisi dans un dialogue natif ; `None` dans le résultat : annulé.
pub type DialogSlot = std::sync::Arc<std::sync::Mutex<Option<Option<PathBuf>>>>;

/// Dialogue de fichier. Linux : zenity, dans un fil, l'interface continue de se dessiner.
#[cfg(not(any(windows, target_os = "macos")))]
pub fn file_dialog(ctx: &egui::Context, kind: DialogKind, title: &str, start: PathBuf) -> DialogSlot {
    let slot: DialogSlot = Default::default();
    let mut args: Vec<String> = vec!["--file-selection".into(), format!("--title={title}")];
    match kind {
        DialogKind::OpenFile => {}
        DialogKind::SaveAs => args.extend(["--save".into(), "--confirm-overwrite".into()]),
        DialogKind::OpenProject => args.push("--directory".into()),
    }
    let mut start = start.display().to_string();
    if kind != DialogKind::SaveAs && !start.ends_with('/') {
        start.push('/');
    }
    args.push(format!("--filename={start}"));
    let (s, ctx) = (slot.clone(), ctx.clone());
    std::thread::spawn(move || {
        let out = std::process::Command::new("zenity").args(&args).output();
        let path = out.ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).filter(|p| !p.is_empty()).map(PathBuf::from);
        *s.lock().unwrap() = Some(path);
        ctx.request_repaint();
    });
    slot
}

/// Dialogue de fichier natif de Windows et de macOS (rfd), modal comme partout chez eux.
#[cfg(any(windows, target_os = "macos"))]
pub fn file_dialog(_ctx: &egui::Context, kind: DialogKind, title: &str, start: PathBuf) -> DialogSlot {
    let dialog = rfd::FileDialog::new().set_title(title);
    let path = match kind {
        DialogKind::OpenFile => dialog.set_directory(&start).pick_file(),
        DialogKind::OpenProject => dialog.set_directory(&start).pick_folder(),
        DialogKind::SaveAs => {
            let dir = start.parent().map(PathBuf::from).unwrap_or_else(|| start.clone());
            let name = start.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            dialog.set_directory(dir).set_file_name(name).save_file()
        }
    };
    std::sync::Arc::new(std::sync::Mutex::new(Some(path)))
}

/// Le texte du presse-papiers, pour Édition › Coller. Linux : wl-paste (Wayland).
pub fn clipboard_text() -> Option<String> {
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let out = std::process::Command::new("wl-paste").arg("-n").output().ok().filter(|o| o.status.success());
        if let Some(o) = out {
            return Some(String::from_utf8_lossy(&o.stdout).into_owned());
        }
        let out = std::process::Command::new("xclip").args(["-o", "-selection", "clipboard"]).output().ok()?;
        Some(String::from_utf8_lossy(&out.stdout).into_owned())
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        arboard::Clipboard::new().ok()?.get_text().ok()
    }
}

/// Ouvre le terminal du système dans un dossier.
pub fn open_terminal(dir: &std::path::Path) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        // Le terminal choisi par l'utilisateur ($TERMINAL), sinon xdg-terminal-exec, sinon
        // les plus courants.
        let mut candidates: Vec<String> = std::env::var("TERMINAL").ok().into_iter().collect();
        candidates.extend(["xdg-terminal-exec", "kitty", "foot", "alacritty", "ghostty", "wezterm", "gnome-terminal", "konsole", "xterm"].map(String::from));
        let mut last = std::io::Error::other("aucun terminal");
        for c in candidates {
            match std::process::Command::new(&c).current_dir(dir).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn() {
                Ok(_) => return Ok(()),
                Err(e) => last = e,
            }
        }
        Err(last)
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").args(["-a", "Terminal"]).arg(dir).spawn().map(|_| ())
    }
    #[cfg(windows)]
    {
        std::process::Command::new("cmd").args(["/c", "start", "cmd"]).current_dir(dir).spawn().map(|_| ())
    }
}

/// Ouvre une adresse web (http, https, mailto) dans le navigateur du système.
pub fn open_url(url: &str) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    let mut cmd = std::process::Command::new("xdg-open");
    #[cfg(target_os = "macos")]
    let mut cmd = std::process::Command::new("open");
    #[cfg(windows)]
    let mut cmd = {
        let mut c = std::process::Command::new("rundll32");
        c.arg("url.dll,FileProtocolHandler");
        c
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    let mut cmd = std::process::Command::new("xdg-open");
    let mut child = cmd.arg(url).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn()?;
    // Attendu dans un fil : pas de processus zombie.
    std::thread::spawn(move || child.wait());
    Ok(())
}
