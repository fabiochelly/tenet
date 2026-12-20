//! Opérations git lancées depuis l'interface : commit, push, pull, fetch, branches, stash.
//! Chacune tourne dans un fil (git peut prendre du temps sur le réseau) ; jamais d'invite :
//! `GIT_TERMINAL_PROMPT=0` et un éditeur neutre, pour qu'aucune commande n'attende une saisie.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use crate::i18n::{t, tr};

/// Ce qu'une opération a fait, pour l'application.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum JobKind {
    Commit,
    Push,
    Pull,
    Fetch,
    Checkout,
    Stash,
    Rollback,
    Resolve,
    /// Rebase, cherry-pick, revert, et leur suite (continuer, passer, abandonner) : peut
    /// s'arrêter sur des conflits.
    Sequence,
    /// Mise de côté (shelf) : création, réapplication.
    Shelve,
    /// Installation des serveurs de langage (npm), pas une opération git.
    Install,
    /// Commande docker compose.
    Docker,
}

pub type JobSlot = Arc<Mutex<Option<Result<String, String>>>>;

pub struct Job {
    pub kind: JobKind,
    pub label: String,
    pub slot: JobSlot,
}

pub(crate) fn git(top: &Path) -> Command {
    let mut c = crate::platform::command("git");
    c.arg("-C").arg(top).env("GIT_TERMINAL_PROMPT", "0").env("GIT_EDITOR", "true").env("GIT_SEQUENCE_EDITOR", "true").env("LC_ALL", "C");
    c
}

/// Lance `git args` ; Ok(sortie) ou Err(la première ligne d'erreur utile).
pub(crate) fn run(top: &Path, args: &[&str]) -> Result<String, String> {
    run_cmd(git(top).args(args))
}

/// Comme `run`, pour une commande déjà préparée (variables d'environnement…).
pub(crate) fn run_cmd(cmd: &mut Command) -> Result<String, String> {
    let out = cmd.output().map_err(|e| tr!("git introuvable : {}", e))?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    if out.status.success() {
        return Ok(if stdout.trim().is_empty() { stderr } else { stdout });
    }
    let all = format!("{stderr}\n{stdout}");
    let line = all
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("error:") || l.starts_with("fatal:") || l.starts_with("CONFLICT") || l.starts_with("hint: Updates were rejected"))
        .or_else(|| all.lines().map(str::trim).find(|l| !l.is_empty()))
        .unwrap_or("git a échoué");
    // La ligne principale d'abord (le pied de fenêtre la montre), puis le reste du message de
    // git sans ses conseils (« hint: ») : la liste des chemins en cause, par exemple, visible
    // d'un clic sur le message.
    let rest: Vec<&str> = all.lines().map(str::trim_end).filter(|l| !l.trim().is_empty() && l.trim() != line && !l.trim_start().starts_with("hint:")).take(40).collect();
    let head = line.trim_start_matches("error: ").trim_start_matches("fatal: ");
    Err(if rest.is_empty() { head.to_string() } else { format!("{head}\n{}", rest.join("\n")) })
}

pub fn spawn(ctx: &egui::Context, kind: JobKind, label: String, f: impl FnOnce() -> Result<String, String> + Send + 'static) -> Job {
    let slot: JobSlot = Arc::new(Mutex::new(None));
    let (s, ctx) = (slot.clone(), ctx.clone());
    std::thread::spawn(move || {
        let r = f();
        *s.lock().unwrap() = Some(r);
        ctx.request_repaint();
    });
    Job { kind, label, slot }
}

/// Pousse la branche courante ; sans branche amont, la crée sur `origin`.
pub(crate) fn push_now(top: &Path) -> Result<String, String> {
    let has_upstream = run(top, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]).is_ok();
    let args: &[&str] = if has_upstream { &["push"] } else { &["push", "-u", "origin", "HEAD"] };
    let out = git(top).args(args).output().map_err(|e| tr!("git introuvable : {}", e))?;
    if out.status.success() {
        return Ok(t("Poussé vers le dépôt distant").to_string());
    }
    Err(push_error(&String::from_utf8_lossy(&out.stderr)))
}

/// L'échec d'un push, en clair : la cause plutôt que « failed to push some refs ».
fn push_error(stderr: &str) -> String {
    let low = stderr.to_ascii_lowercase();
    if low.contains("non-fast-forward") || low.contains("fetch first") || low.contains("updates were rejected") {
        return t("le dépôt distant a des commits que vous n'avez pas : récupérez-les d'abord (pull), puis poussez").to_string();
    }
    if low.contains("could not read username") || low.contains("authentication failed") || low.contains("permission denied") || low.contains("403") {
        return t("authentification refusée par le dépôt distant (identifiants ou clé SSH)").to_string();
    }
    if low.contains("could not resolve host") || low.contains("unable to access") || low.contains("connection timed out") {
        return t("dépôt distant injoignable (réseau)").to_string();
    }
    if low.contains("pre-push hook") || low.contains("hook declined") {
        return t("refusé par un hook pre-push").to_string();
    }
    stderr
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("! [") || l.starts_with("remote: error") || l.starts_with("fatal:"))
        .or_else(|| stderr.lines().map(str::trim).find(|l| !l.is_empty()))
        .unwrap_or("git a échoué")
        .trim_start_matches("fatal: ")
        .to_string()
}

/// Met des fichiers ou dossiers dans l'index. Ceux que git suit déjà passent par `add -u`
/// (modifiés, supprimés) : un fichier suivi dans un dossier ignoré (`/batches/` dans le
/// .gitignore) y entre, alors que `add -A` l'indexe puis échoue sur le dossier ignoré. Les
/// autres (nouveaux) par `add` : un fichier ignoré n'y est pas ajouté sans `-f`.
pub(crate) fn stage(top: &Path, paths: &[String]) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    // Les chemins dont l'index connaît quelque chose (un fichier supprimé du disque y est
    // encore) ; les autres sont de nouveaux fichiers ou dossiers.
    let mut ls = vec!["ls-files", "-z", "--cached", "--"];
    ls.extend(paths.iter().map(String::as_str));
    let known = run(top, &ls)?;
    let known: Vec<&str> = known.split('\0').filter(|p| !p.is_empty()).collect();
    let (tracked, new): (Vec<&str>, Vec<&str>) = paths.iter().map(String::as_str).partition(|p| {
        let dir = format!("{}/", p.trim_end_matches('/'));
        known.iter().any(|k| k == p || k.starts_with(&dir))
    });
    if !tracked.is_empty() {
        let mut args = vec!["add", "-u", "--"];
        args.extend(&tracked);
        run(top, &args)?;
    }
    // Inconnus de l'index et absents du disque : une suppression déjà indexée (`git rm`), que le
    // commit prend tel quel ; `git add` refuserait ce chemin introuvable.
    let new: Vec<&str> = new.into_iter().filter(|p| std::fs::symlink_metadata(top.join(p)).is_ok()).collect();
    if !new.is_empty() {
        let mut args = vec!["add", "-A", "--"];
        args.extend(new);
        run(top, &args)?;
    }
    Ok(())
}

/// Valide les fichiers donnés (chemins relatifs à `top`), puis pousse si demandé.
pub fn commit(ctx: &egui::Context, top: &Path, files: Vec<PathBuf>, message: String, amend: bool, push: bool) -> Job {
    let top = top.to_path_buf();
    let label = if push { t("Validation et envoi…") } else { t("Validation…") }.to_string();
    spawn(ctx, JobKind::Commit, label, move || {
        let paths: Vec<String> = files.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        stage(&top, &paths)?;
        let mut args = vec!["commit", "-m", message.as_str()];
        if amend {
            args.push("--amend");
        }
        if !paths.is_empty() {
            args.push("--");
            args.extend(paths.iter().map(String::as_str));
        }
        let out = run(&top, &args)?;
        // « [main 1a2b3c4] message » : on garde la branche et le commit.
        let head = out.lines().next().unwrap_or("").trim().to_string();
        let done = tr!("Validé : {}", head);
        if push {
            // Le commit est fait même si l'envoi échoue : on le dit.
            push_now(&top).map(|p| format!("{done}  ·  {p}")).map_err(|e| tr!("commit fait, mais l'envoi a échoué : {}", e))
        } else {
            Ok(done)
        }
    })
}

pub fn push(ctx: &egui::Context, top: &Path) -> Job {
    let top = top.to_path_buf();
    spawn(ctx, JobKind::Push, t("Envoi (push)…").to_string(), move || push_now(&top))
}

pub fn pull(ctx: &egui::Context, top: &Path) -> Job {
    let top = top.to_path_buf();
    spawn(ctx, JobKind::Pull, t("Mise à jour (pull)…").to_string(), move || {
        let out = run(&top, &["pull", "--no-edit"])?;
        Ok(if out.contains("Already up to date") { t("Déjà à jour").to_string() } else { t("Projet mis à jour").to_string() })
    })
}

pub fn fetch(ctx: &egui::Context, top: &Path) -> Job {
    let top = top.to_path_buf();
    spawn(ctx, JobKind::Fetch, t("Récupération (fetch)…").to_string(), move || run(&top, &["fetch", "--all", "--prune"]).map(|_| t("Dépôts distants récupérés").to_string()))
}

/// Passe sur une branche ; une branche distante (`origin/x`) donne une branche locale qui la suit.
pub fn checkout(ctx: &egui::Context, top: &Path, branch: String, create: bool) -> Job {
    let top = top.to_path_buf();
    spawn(ctx, JobKind::Checkout, tr!("Passage sur {}…", branch), move || {
        if create {
            run(&top, &["switch", "-c", &branch])?;
        } else if let Some((_, local)) = branch.split_once('/').filter(|_| run(&top, &["show-ref", "--verify", "--quiet", &format!("refs/remotes/{branch}")]).is_ok()) {
            if run(&top, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{local}")]).is_ok() {
                run(&top, &["switch", local])?;
            } else {
                run(&top, &["switch", "--track", &branch])?;
            }
        } else {
            run(&top, &["switch", &branch])?;
        }
        Ok(tr!("Branche courante : {}", branch.split_once('/').filter(|_| !create).map_or(branch.as_str(), |(_, l)| l)))
    })
}

pub fn stash_push(ctx: &egui::Context, top: &Path, message: String) -> Job {
    let top = top.to_path_buf();
    spawn(ctx, JobKind::Stash, t("Mise de côté…").to_string(), move || {
        let mut args = vec!["stash", "push", "--include-untracked"];
        if !message.is_empty() {
            args.extend(["-m", message.as_str()]);
        }
        let out = run(&top, &args)?;
        if out.contains("No local changes") {
            return Err(t("Aucune modification à mettre de côté").to_string());
        }
        Ok(t("Modifications mises de côté").to_string())
    })
}

/// Réapplique une mise de côté (`stash@{n}`) ; `pop` la retire de la liste si tout s'est bien passé.
pub fn stash_apply(ctx: &egui::Context, top: &Path, name: String, pop: bool) -> Job {
    let top = top.to_path_buf();
    spawn(ctx, JobKind::Stash, t("Réapplication…").to_string(), move || {
        run(&top, &["stash", if pop { "pop" } else { "apply" }, &name])?;
        Ok(t("Modifications réappliquées").to_string())
    })
}

/// Remet des fichiers suivis comme dans HEAD (index et copie de travail).
pub fn rollback(ctx: &egui::Context, top: &Path, files: Vec<PathBuf>) -> Job {
    let top = top.to_path_buf();
    spawn(ctx, JobKind::Rollback, t("Annulation des modifications…").to_string(), move || {
        let paths: Vec<String> = files.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        let mut args = vec!["restore", "--source=HEAD", "--staged", "--worktree", "--"];
        args.extend(paths.iter().map(String::as_str));
        run(&top, &args)?;
        Ok(tr!("{} fichier(s) remis comme dans HEAD", paths.len()))
    })
}

/// Ajoute des fichiers ou dossiers à l'index (`git add`).
pub fn add(ctx: &egui::Context, top: &Path, files: Vec<PathBuf>) -> Job {
    let top = top.to_path_buf();
    spawn(ctx, JobKind::Resolve, t("Ajout à git…").to_string(), move || {
        let paths: Vec<String> = files.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        stage(&top, &paths)?;
        Ok(tr!("Ajouté à git : {}", paths.join(", ")))
    })
}

/// Cesse de suivre des fichiers sans les effacer du disque (`git rm --cached`).
pub fn untrack(ctx: &egui::Context, top: &Path, files: Vec<PathBuf>) -> Job {
    let top = top.to_path_buf();
    spawn(ctx, JobKind::Resolve, t("Retrait du suivi git…").to_string(), move || {
        let paths: Vec<String> = files.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        let mut args = vec!["rm", "-r", "--cached", "--quiet", "--"];
        args.extend(paths.iter().map(String::as_str));
        run(&top, &args)?;
        Ok(tr!("Plus suivi par git (fichiers conservés) : {}", paths.join(", ")))
    })
}

/// Marque un fichier comme résolu (`git add`).
pub fn mark_resolved(ctx: &egui::Context, top: &Path, rel: PathBuf) -> Job {
    let top = top.to_path_buf();
    spawn(ctx, JobKind::Resolve, t("Marquage comme résolu…").to_string(), move || {
        run(&top, &["add", "--", &rel.to_string_lossy()])?;
        Ok(tr!("Conflit résolu : {}", rel.display()))
    })
}

/// Le message du dernier commit (pour « Modifier le dernier commit »).
pub fn last_message(top: &Path) -> String {
    run(top, &["log", "-1", "--format=%B"]).map(|s| s.trim_end().to_string()).unwrap_or_default()
}

/// Branches, distantes, mises de côté, et l'état de la branche courante.
#[derive(Clone, Default, Debug)]
pub struct Refs {
    pub current: String,
    /// (nom, branche amont, « ahead 1, behind 2 », date relative)
    pub local: Vec<(String, String, String, String)>,
    pub remote: Vec<(String, String)>,
    /// (stash@{n}, message, date relative)
    pub stashes: Vec<(String, String, String)>,
    pub ahead: usize,
    pub behind: usize,
}

pub type RefsSlot = Arc<Mutex<Option<Refs>>>;

pub fn refs(ctx: &egui::Context, top: &Path) -> RefsSlot {
    let slot: RefsSlot = Default::default();
    let (s, ctx, top) = (slot.clone(), ctx.clone(), top.to_path_buf());
    std::thread::spawn(move || {
        let r = read_refs(&top);
        *s.lock().unwrap() = Some(r);
        ctx.request_repaint();
    });
    slot
}

pub fn read_refs(top: &Path) -> Refs {
    let mut r = Refs { current: run(top, &["branch", "--show-current"]).unwrap_or_default().trim().to_string(), ..Default::default() };
    if let Ok(out) = run(top, &["for-each-ref", "--sort=-committerdate", "--format=%(refname)%00%(upstream:short)%00%(upstream:track,nobracket)%00%(committerdate:relative)", "refs/heads", "refs/remotes"]) {
        for l in out.lines() {
            let f: Vec<&str> = l.split('\0').collect();
            if f.len() < 4 {
                continue;
            }
            if let Some(name) = f[0].strip_prefix("refs/heads/") {
                r.local.push((name.to_string(), f[1].to_string(), f[2].to_string(), f[3].to_string()));
            } else if let Some(name) = f[0].strip_prefix("refs/remotes/")
                && !name.ends_with("/HEAD")
            {
                r.remote.push((name.to_string(), f[3].to_string()));
            }
        }
    }
    if let Ok(out) = run(top, &["stash", "list", "--format=%gd%x00%s%x00%cr"]) {
        for l in out.lines() {
            let f: Vec<&str> = l.split('\0').collect();
            if f.len() == 3 {
                r.stashes.push((f[0].to_string(), f[1].to_string(), f[2].to_string()));
            }
        }
    }
    (r.ahead, r.behind) = ahead_behind(top);
    r
}

/// Commits à pousser et à tirer par rapport à la branche amont.
pub fn ahead_behind(top: &Path) -> (usize, usize) {
    let Ok(out) = run(top, &["rev-list", "--left-right", "--count", "HEAD...@{u}"]) else { return (0, 0) };
    let mut it = out.split_whitespace().map(|n| n.parse().unwrap_or(0));
    (it.next().unwrap_or(0), it.next().unwrap_or(0))
}

/// Ce que dit `git status --porcelain=v2 --branch -z` : un seul processus pour HEAD, l'avance
/// et le retard sur la branche amont, et les fichiers modifiés.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    /// Commit de HEAD (vide avant le premier commit).
    pub head: String,
    pub ahead: usize,
    pub behind: usize,
    /// Code à deux lettres comme en porcelain v1 (« M », « A », « ?? », «  M »…, espaces de fin
    /// retirés), chemin relatif au dépôt.
    pub files: Vec<(String, PathBuf)>,
}

pub fn parse_status_v2(out: &str) -> Status {
    let mut st = Status::default();
    let mut parts = out.split('\0');
    while let Some(entry) = parts.next() {
        if let Some(h) = entry.strip_prefix("# branch.oid ") {
            st.head = if h == "(initial)" { String::new() } else { h.to_string() };
        } else if let Some(ab) = entry.strip_prefix("# branch.ab ") {
            let mut it = ab.split_whitespace().map(|n| n.trim_start_matches(['+', '-']).parse().unwrap_or(0));
            st.ahead = it.next().unwrap_or(0);
            st.behind = it.next().unwrap_or(0);
        } else if let Some(path) = entry.strip_prefix("? ") {
            st.files.push(("??".into(), PathBuf::from(path)));
        } else if let Some(rest) = entry.strip_prefix("1 ").or_else(|| entry.strip_prefix("2 ")).or_else(|| entry.strip_prefix("u ")) {
            // Champs avant le chemin : 1 → 7, 2 → 8 (le score), u → 9 ; le chemin peut contenir
            // des espaces.
            let fields = match entry.as_bytes()[0] {
                b'1' => 7,
                b'2' => 8,
                _ => 9,
            };
            let mut it = rest.splitn(fields + 1, ' ');
            let xy = it.next().unwrap_or("");
            let Some(path) = it.nth(fields - 1) else { continue };
            let code: String = xy.chars().map(|c| if c == '.' { ' ' } else { c }).collect();
            st.files.push((code.trim_end().to_string(), PathBuf::from(path)));
            if entry.starts_with('2') {
                parts.next(); // l'ancien nom
            }
        }
    }
    // Fichiers suivis d'abord, puis les non suivis ; par chemin.
    st.files.sort_by(|a, b| (a.0 == "??", &a.1).cmp(&(b.0 == "??", &b.1)));
    st
}

/// La racine du dépôt qui contient `dir` (le dossier qui a un `.git`, dossier ou fichier
/// d'arbre de travail), sans lancer git.
pub fn find_top(dir: &Path) -> Option<PathBuf> {
    dir.ancestors().find(|d| d.join(".git").exists()).map(Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_v2_is_parsed_like_v1() {
        let out = "# branch.oid 0123abcd\0# branch.head main\0# branch.upstream origin/main\0# branch.ab +2 -3\01 .M N... 100644 100644 100644 aaa bbb src/a b.rs\01 A. N... 000000 100644 100644 000 ccc new.rs\02 R. N... 100644 100644 100644 ddd ddd R100 dir/new name.rs\0dir/old.rs\0u UU N... 100644 100644 100644 100644 e f g conflict.rs\0? z.txt\0? a.txt\0";
        let st = parse_status_v2(out);
        assert_eq!(st.head, "0123abcd");
        assert_eq!((st.ahead, st.behind), (2, 3));
        let files: Vec<(&str, &str)> = st.files.iter().map(|(c, p)| (c.as_str(), p.to_str().unwrap())).collect();
        assert_eq!(files, vec![("UU", "conflict.rs"), ("R", "dir/new name.rs"), ("A", "new.rs"), (" M", "src/a b.rs"), ("??", "a.txt"), ("??", "z.txt")]);
        assert_eq!(parse_status_v2("# branch.oid (initial)\0# branch.head main\0").head, "");
    }

    #[test]
    fn status_v2_matches_git() {
        let d = repo();
        std::fs::write(d.join("a.txt"), "a\n").unwrap();
        run(&d, &["add", "."]).unwrap();
        run(&d, &["commit", "-qm", "init"]).unwrap();
        std::fs::write(d.join("a.txt"), "b\n").unwrap();
        std::fs::write(d.join("n.txt"), "n\n").unwrap();
        let out = run(&d, &["status", "--porcelain=v2", "--branch", "-z", "--untracked-files=all"]).unwrap();
        let st = parse_status_v2(&out);
        assert_eq!(st.head, run(&d, &["rev-parse", "HEAD"]).unwrap().trim());
        assert_eq!(st.files, vec![(" M".to_string(), PathBuf::from("a.txt")), ("??".to_string(), PathBuf::from("n.txt"))]);
        assert_eq!(find_top(&d.join("sub/dir")), Some(d.clone()));
        let _ = std::fs::remove_dir_all(d);
    }

    fn repo() -> PathBuf {
        let d = std::env::temp_dir().join(format!("tenet-git-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&d).unwrap();
        for args in [&["init", "-q", "-b", "main"][..], &["config", "user.email", "t@example.invalid"], &["config", "user.name", "T"]] {
            run(&d, args).unwrap();
        }
        d
    }

    #[test]
    fn a_tracked_file_in_an_ignored_folder_is_staged() {
        let d = repo();
        std::fs::create_dir_all(d.join("batches")).unwrap();
        std::fs::write(d.join("batches/m.py"), "a\n").unwrap();
        std::fs::write(d.join("gone.txt"), "g\n").unwrap();
        run(&d, &["add", "."]).unwrap();
        run(&d, &["commit", "-qm", "init"]).unwrap();
        std::fs::write(d.join(".gitignore"), "/batches/\n").unwrap();
        std::fs::write(d.join("batches/m.py"), "b\n").unwrap();
        std::fs::remove_file(d.join("gone.txt")).unwrap();
        std::fs::create_dir_all(d.join("dir")).unwrap();
        std::fs::write(d.join("dir/new.txt"), "n\n").unwrap();
        stage(&d, &["batches/m.py".into(), "gone.txt".into(), ".gitignore".into(), "dir".into()]).unwrap();
        let st = run(&d, &["status", "--porcelain"]).unwrap();
        let mut lines: Vec<&str> = st.lines().collect();
        lines.sort();
        assert_eq!(lines, vec!["A  .gitignore", "A  dir/new.txt", "D  gone.txt", "M  batches/m.py"]);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_deletion_already_staged_is_committed() {
        // `git rm` fait avant : le fichier n'est plus ni sur le disque ni dans l'index.
        let d = repo();
        std::fs::write(d.join("gone.php"), "g\n").unwrap();
        std::fs::write(d.join("kept.php"), "k\n").unwrap();
        run(&d, &["add", "."]).unwrap();
        run(&d, &["commit", "-qm", "init"]).unwrap();
        run(&d, &["rm", "-q", "gone.php"]).unwrap();
        std::fs::write(d.join("kept.php"), "k2\n").unwrap();
        let paths = vec!["gone.php".to_string(), "kept.php".to_string()];
        stage(&d, &paths).unwrap();
        let mut args = vec!["commit", "-qm", "suppression", "--"];
        args.extend(paths.iter().map(String::as_str));
        run(&d, &args).unwrap();
        assert_eq!(run(&d, &["status", "--porcelain"]).unwrap(), "");
        assert_eq!(run(&d, &["ls-files"]).unwrap().trim(), "kept.php");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn commit_only_checked_files_then_stash_and_branches() {
        let d = repo();
        std::fs::write(d.join("a.txt"), "a\n").unwrap();
        std::fs::write(d.join("b.txt"), "b\n").unwrap();
        run(&d, &["add", "."]).unwrap();
        run(&d, &["commit", "-qm", "init"]).unwrap();
        std::fs::write(d.join("a.txt"), "a2\n").unwrap();
        std::fs::write(d.join("b.txt"), "b2\n").unwrap();
        std::fs::write(d.join("new.txt"), "n\n").unwrap();
        // Comme `commit()`, sans fil : add puis commit des seuls fichiers cochés.
        stage(&d, &["a.txt".into(), "new.txt".into()]).unwrap();
        run(&d, &["commit", "-m", "deux", "--", "a.txt", "new.txt"]).unwrap();
        let st = run(&d, &["status", "--porcelain"]).unwrap();
        assert_eq!(st.trim(), "M b.txt");
        // Mise de côté, puis liste.
        run(&d, &["stash", "push", "--include-untracked", "-m", "essai"]).unwrap();
        let r = read_refs(&d);
        assert_eq!(r.current, "main");
        assert_eq!(r.stashes.len(), 1);
        assert!(r.stashes[0].1.contains("essai"));
        assert_eq!(r.local.iter().map(|b| b.0.as_str()).collect::<Vec<_>>(), ["main"]);
        // Message d'erreur lisible.
        let e = run(&d, &["switch", "nulle-part"]).unwrap_err();
        assert!(e.contains("nulle-part"), "{e}");
        let _ = std::fs::remove_dir_all(&d);
    }
}
