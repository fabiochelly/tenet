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

/// Tests : jamais les dossiers de l'utilisateur. Un test qui lance l'application (ou écrit des
/// réglages, l'état, l'historique) écrirait sinon dans ses vrais fichiers — l'état d'un projet de
/// test a déjà écrasé ses projets récents et ses sessions. Sauf environnement isolé exprès
/// (TENET_TEST_ISOLATED, posé par le banc d'essai avec HOME et XDG_* temporaires).
#[cfg(test)]
fn test_dir(kind: &str) -> Option<PathBuf> {
    if std::env::var_os("TENET_TEST_ISOLATED").is_some() {
        return None;
    }
    let d = std::env::temp_dir().join(format!("tenet-test-{}", std::process::id())).join(kind);
    let _ = std::fs::create_dir_all(&d);
    Some(d)
}

/// Où ranger les réglages : ~/.config (XDG) sous Linux.
pub fn config_dir() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(d) = test_dir("config") {
        return Some(d);
    }
    #[cfg(target_os = "macos")]
    return home().map(|h| h.join("Library/Application Support"));
    #[cfg(windows)]
    return std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(not(any(windows, target_os = "macos")))]
    return std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| home().map(|h| h.join(".config")));
}

/// Où ranger l'état (projets récents…) : ~/.local/state (XDG) sous Linux.
pub fn state_dir() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(d) = test_dir("state") {
        return Some(d);
    }
    #[cfg(target_os = "macos")]
    return home().map(|h| h.join("Library/Application Support"));
    #[cfg(windows)]
    return std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(not(any(windows, target_os = "macos")))]
    return std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).or_else(|| home().map(|h| h.join(".local/state")));
}

/// Le chemin absolu, liens résolus. Sous Windows, sans le préfixe « \\?\ » que donne
/// `canonicalize` (git, les serveurs de langage et l'affichage veulent « C:\… »).
pub fn canonical(p: &std::path::Path) -> PathBuf {
    let c = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    #[cfg(windows)]
    {
        let s = c.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\")
            && rest.as_bytes().get(1) == Some(&b':')
        {
            return PathBuf::from(rest);
        }
    }
    c
}

/// Les données de Tenet (outils téléchargés, modèles, serveurs de langage) :
/// ~/.local/share/tenet (XDG) sous Linux, ~/Library/Application Support/tenet sous macOS,
/// %LOCALAPPDATA%\tenet sous Windows.
pub fn data_dir() -> PathBuf {
    #[cfg(test)]
    if let Some(d) = test_dir("data") {
        return d.join("tenet");
    }
    #[cfg(target_os = "macos")]
    let base = home().map(|h| h.join("Library/Application Support"));
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).or_else(|| home().map(|h| h.join("AppData/Local")));
    #[cfg(not(any(windows, target_os = "macos")))]
    let base = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).or_else(|| home().map(|h| h.join(".local/share")));
    base.unwrap_or_else(|| PathBuf::from(".")).join("tenet")
}

/// Les noms de fichier possibles d'un programme : `ruff` sous Unix ; `ruff.exe`, `ruff.cmd`
/// (scripts npm), `ruff.bat` sous Windows. Un nom qui a déjà son extension reste tel quel.
pub fn exe_names(name: &str) -> Vec<String> {
    if cfg!(windows) && std::path::Path::new(name).extension().is_none() {
        ["exe", "cmd", "bat", "com"].iter().map(|x| format!("{name}.{x}")).collect()
    } else {
        vec![name.to_string()]
    }
}

/// Un fichier qu'on peut lancer (bit x sous Unix ; un fichier sous Windows).
pub fn is_executable(p: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    p.is_file()
}

/// Le programme `name` dans un de ces dossiers (avec son extension sous Windows).
pub fn find_in<I: IntoIterator<Item = PathBuf>>(dirs: I, name: &str) -> Option<PathBuf> {
    let names = exe_names(name);
    dirs.into_iter().flat_map(|d| names.iter().map(move |n| d.join(n)).collect::<Vec<_>>()).find(|p| is_executable(p))
}

/// Le programme `name` : d'abord ceux que Tenet a téléchargés, puis le PATH.
pub fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect::<Vec<_>>()).unwrap_or_default();
    find_in(crate::tools::bin_dirs().into_iter().chain(path), name)
}

/// Une commande prête à lancer `program`. Un nom nu est cherché comme le ferait le shell
/// (outils de Tenet, puis PATH ; sous Windows aussi les scripts .cmd que `Command` ne trouve
/// pas seul). Sous Windows, aucune fenêtre de console ne s'ouvre (Tenet est une application
/// graphique sans console) ; partout, les dossiers des outils de Tenet passent devant le PATH
/// de l'enfant (un script npm y trouve `node`).
pub fn command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let program = program.as_ref();
    let bare = std::path::Path::new(program).components().count() == 1;
    let resolved = bare.then(|| program.to_str().and_then(which)).flatten();
    let mut cmd = std::process::Command::new(resolved.as_deref().map(|p| p.as_os_str()).unwrap_or(program));
    if let Some(path) = crate::tools::child_path() {
        cmd.env("PATH", path);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Comme [`command`], pour un enfant qui s'arrête avec Tenet (voir [`tie_to_parent`]), mais
/// lancé sans `fork` sous Linux : `setpriv --pdeathsig KILL -- programme …` pose le même signal
/// à la mort du parent, puis devient le programme (même processus, même pid).
///
/// Un `pre_exec` (ce que fait `tie_to_parent`) oblige la bibliothèque standard à lancer par
/// `fork` au lieu de `posix_spawn` : le noyau recopie alors les tables de pages de tout Tenet
/// (des centaines de Mo d'index et d'arbres) et protège chacune de ses pages en écriture ;
/// chaque page réécrite ensuite par Tenet coûte une faute. Mesuré sur un processus de 300 Mo :
/// 7 ms de processeur pour le lancement, puis 70 à 90 ms de fautes en réécrivant sa mémoire
/// (1 Go : 23 ms et 200 ms) ; sans `pre_exec`, 0,1 ms et rien ensuite.
///
/// Les arguments, l'environnement, le dossier et les entrées-sorties se règlent ensuite comme
/// d'habitude (ils passent par `setpriv` à l'enfant). Sans `setpriv` capable de `--pdeathsig`
/// (util-linux 2.33 et plus), ou pour un programme qui n'est pas un fichier au chemin absolu
/// (introuvable : l'erreur de lancement doit rester la même), c'est `tie_to_parent`.
pub fn tied_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    #[allow(unused_mut)]
    let mut cmd = command(program);
    #[cfg(target_os = "linux")]
    {
        let prog = std::path::Path::new(cmd.get_program());
        // Banc : TENET_BENCH_FORK=1 lance comme avant (par `fork`), pour comparer.
        #[cfg(test)]
        let fork = std::env::var_os("TENET_BENCH_FORK").is_some();
        #[cfg(not(test))]
        let fork = false;
        if !fork
            && prog.is_absolute()
            && prog.is_file()
            && let Some(setpriv) = setpriv()
        {
            let mut wrapped = std::process::Command::new(setpriv);
            wrapped.args(["--pdeathsig", "KILL", "--"]).arg(prog);
            // `command` ne pose que le PATH de l'enfant.
            for (k, v) in cmd.get_envs() {
                match v {
                    Some(v) => wrapped.env(k, v),
                    None => wrapped.env_remove(k),
                };
            }
            return wrapped;
        }
        tie_to_parent(&mut cmd);
    }
    cmd
}

/// `setpriv` s'il sait poser le signal à la mort du parent (essayé une fois : `setpriv
/// --pdeathsig KILL -- setpriv --version`, lancé sans `fork`).
#[cfg(target_os = "linux")]
pub fn setpriv() -> Option<&'static std::path::Path> {
    static SETPRIV: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    SETPRIV
        .get_or_init(|| {
            let p = ["/usr/bin/setpriv", "/bin/setpriv", "/usr/sbin/setpriv", "/sbin/setpriv"].into_iter().map(PathBuf::from).find(|p| is_executable(p))?;
            let ok = std::process::Command::new(&p)
                .args(["--pdeathsig", "KILL", "--"])
                .arg(&p)
                .arg("--version")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            ok.then_some(p)
        })
        .as_deref()
}

/// L'enfant s'arrête avec Tenet, même après un plantage de Tenet : signal à la mort du parent
/// sous Linux. (Windows : voir [`adopt`] ; macOS n'a pas d'équivalent, l'enfant est arrêté
/// à la fermeture normale.) Lance par `fork` (voir [`tied_command`], à préférer).
pub fn tie_to_parent(cmd: &mut std::process::Command) {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: prctl seulement, permis entre fork et exec. SIGKILL, pas SIGTERM : l'arrêt
        // « propre » de llama-server reste parfois bloqué (pilote GPU), et il survivait à Tenet.
        unsafe {
            cmd.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                Ok(())
            });
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = cmd;
}

/// Après le lancement : sous Windows, l'enfant entre dans un « job » fermé par le système à la
/// mort de Tenet, qui l'arrête alors.
pub fn adopt(child: &std::process::Child) {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::*;
        static JOB: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        let job = *JOB.get_or_init(|| {
            // SAFETY: appels Win32 sur un job anonyme créé ici, gardé ouvert jusqu'à la fin.
            unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job.is_null() {
                    return 0;
                }
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                SetInformationJobObject(job, JobObjectExtendedLimitInformation, &info as *const _ as *const _, std::mem::size_of_val(&info) as u32);
                job as usize
            }
        });
        if job != 0 {
            // SAFETY: le job et le processus sont valides.
            unsafe {
                AssignProcessToJobObject(job as _, child.as_raw_handle() as _);
            }
        }
    }
    #[cfg(not(windows))]
    let _ = child;
}

/// Le décalage de l'heure locale sur UTC, en secondes (heure d'été comprise).
pub fn local_offset_secs() -> i64 {
    tenet_db::config::local_offset_secs()
}

/// macOS : une application lancée par le Finder ou le Dock reçoit un PATH minimal
/// (/usr/bin:/bin…), sans Homebrew ni ~/.cargo/bin. On reprend celui du shell de connexion
/// (comme VS Code), avec les dossiers usuels à défaut. À appeler au démarrage, avant tout fil.
pub fn complete_path() {
    #[cfg(target_os = "macos")]
    {
        let current = std::env::var_os("PATH").unwrap_or_default();
        let mut dirs: Vec<PathBuf> = std::env::split_paths(&current).collect();
        let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/zsh".into());
        let from_shell = (|| {
            let mut child = std::process::Command::new(shell).args(["-l", "-c", "printf %s \"$PATH\""]).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).spawn().ok()?;
            let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while std::time::Instant::now() < until {
                if child.try_wait().ok()?.is_some() {
                    let mut s = String::new();
                    std::io::Read::read_to_string(&mut child.stdout.take()?, &mut s).ok()?;
                    return Some(s);
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            let _ = child.kill();
            None
        })();
        let mut extra: Vec<PathBuf> = from_shell.map(|s| std::env::split_paths(s.trim()).collect()).unwrap_or_default();
        extra.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
        extra.extend(home().into_iter().flat_map(|h| [h.join(".cargo/bin"), h.join(".local/bin")]));
        for d in extra {
            if !d.as_os_str().is_empty() && !dirs.contains(&d) {
                dirs.push(d);
            }
        }
        if let Ok(p) = std::env::join_paths(dirs) {
            // SAFETY: appelé au début de main, avant le premier fil.
            unsafe { std::env::set_var("PATH", p) };
        }
    }
}

/// Le shell du terminal intégré : $SHELL sous Unix (zsh, le défaut de macOS, ou bash à
/// défaut) ; PowerShell 7 (pwsh) s'il est installé sous Windows, sinon Windows PowerShell.
pub fn default_shell() -> String {
    #[cfg(windows)]
    {
        which("pwsh").map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| "powershell.exe".into())
    }
    #[cfg(not(windows))]
    {
        let fallback = if cfg!(target_os = "macos") { "/bin/zsh" } else { "/bin/bash" };
        std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| fallback.into())
    }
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
    // Windows Terminal s'il est là, sinon une console PowerShell.
    #[cfg(windows)]
    {
        if let Some(wt) = which("wt") {
            return std::process::Command::new(wt).arg("-d").arg(dir).spawn().map(|_| ());
        }
        std::process::Command::new("cmd").args(["/c", "start", "", "powershell.exe", "-NoExit"]).current_dir(dir).spawn().map(|_| ())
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

/// Les résultats gardés sur disque d'un lancement à l'autre (inspections, références) sont-ils
/// lus et écrits ? Toujours dans l'application ; dans les essais, jamais (ils n'écrivent pas
/// dans le dossier d'état de l'utilisateur), sauf le banc du lancement, dans un dossier d'état
/// à lui (TENET_BENCH_DISK et TENET_TEST_ISOLATED).
pub fn disk_caches() -> bool {
    !cfg!(test) || (std::env::var_os("TENET_BENCH_DISK").is_some() && std::env::var_os("TENET_TEST_ISOLATED").is_some())
}

/// Après un gros travail sur le groupe de fils commun (rayon : balayage des inspections) : chacun
/// de ses fils rend au système les pages libres de son tas. mimalloc ne les rend qu'à la
/// prochaine allocation du fil, et un fil de rayon se tait jusqu'au travail suivant (banc
/// bench_memoire : une quinzaine de Mo gardés par seize fils au repos). Sans attendre les fils.
pub fn release_pool_memory() {
    unsafe extern "C" {
        fn mi_collect(force: bool);
    }
    // SAFETY: mimalloc rend les pages libres du tas du fil appelant ; aucun bloc vivant ne bouge.
    rayon::spawn_broadcast(|_| unsafe { mi_collect(true) });
}

/// Réveille l'interface pour un résultat arrivé d'un autre fil et lu avant d'être dessiné dans
/// l'image (début de l'image, ou avant le dessin de ce qu'il change) : une seule image.
/// `request_repaint` en vaut deux (egui repeint une seconde fois « pour laisser les choses se
/// stabiliser »), la seconde identique à la première ; une demande avec délai n'en vaut qu'une.
/// Un résultat lu après le dessin (fin de l'image) garde `request_repaint`.
pub fn wake_once(ctx: &egui::Context) {
    ctx.request_repaint_after(std::time::Duration::from_millis(1));
}

/// Le fil appelant passe en priorité basse (index, recherche, usages) : il ne prend plus le
/// processeur au fil de l'interface quand les cœurs sont tous occupés. Linux : `nice` 10 pour ce
/// seul fil ; macOS : qualité de service « utility » (et les cœurs économes) ; Windows : mode
/// arrière-plan du fil.
pub fn background_thread() {
    #[cfg(target_os = "linux")]
    // SAFETY: change la priorité du seul fil appelant (identifié par son tid).
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, libc::gettid() as libc::id_t, 10);
    }
    #[cfg(target_os = "macos")]
    // SAFETY: règle la qualité de service du seul fil appelant.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0);
    }
    #[cfg(windows)]
    // SAFETY: GetCurrentThread renvoie un pseudo-handle du fil appelant, sans rien à fermer.
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
        SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tied_tests {
    use std::io::Write;
    use std::process::Stdio;

    /// Un enfant de `tied_command` : ses entrées-sorties et son dossier comme demandés, et
    /// arrêté quand le fil qui l'a lancé s'arrête (comme avec `pre_exec`).
    #[test]
    fn tied_child_keeps_stdio_and_dies_with_its_thread() {
        let mut cmd = super::tied_command("cat");
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).current_dir("/");
        let mut child = cmd.spawn().unwrap();
        child.stdin.take().unwrap().write_all(b"bonjour").unwrap();
        assert_eq!(child.wait_with_output().unwrap().stdout, b"bonjour");
        let mut cmd = super::tied_command("pwd");
        cmd.current_dir("/usr").stdout(Stdio::piped());
        assert_eq!(cmd.output().unwrap().stdout, b"/usr\n");
        // Un programme introuvable : l'erreur de lancement d'avant.
        let e = super::tied_command("tenet-programme-introuvable").spawn().unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
        let pid = std::thread::spawn(|| {
            let child = super::tied_command("sleep").arg("30").stdin(Stdio::null()).spawn().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(200));
            child.id()
        })
        .join()
        .unwrap();
        let gone = (0..50).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(20));
            // Tué : il n'est plus qu'un zombie (pas attendu) ou a disparu.
            std::fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |s| s.split_whitespace().nth(2) == Some("Z"))
        });
        assert!(gone, "l'enfant a survécu à son fil");
        // SAFETY: attend le zombie de l'enfant lancé ici.
        unsafe {
            libc::waitpid(pid as i32, std::ptr::null_mut(), 0);
        }
    }
}
