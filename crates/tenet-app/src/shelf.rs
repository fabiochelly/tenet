//! Mise de côté à la IntelliJ (shelve), et commit d'une partie des blocs (hunks) d'un fichier.
//!
//! Les modifications choisies (fichiers entiers ou certains blocs) sont lues par `git diff`,
//! puis rangées en patchs, un par fichier, dans `.git/tenet-shelf/<id>/` avec un `meta.json`
//! (nom, date, branche, fichiers). Pourquoi des patchs plutôt que `git stash push -- <chemins>` :
//! - un stash ne sait pas garder une partie d'un fichier (il faudrait `--patch`, interactif) ;
//! - un stash se réapplique en entier : un patch par fichier permet de n'en reprendre qu'une
//!   partie, et de retirer de la mise de côté ce qui a été repris ;
//! - la pile des stash est partagée par tous les arbres de travail du dépôt et par les autres
//!   outils, alors que `.git/tenet-shelf` n'appartient qu'à Tenet ;
//! - un patch est du texte : la liste le montre tel quel, sans relancer git.
//!
//! La mise de côté écrit les patchs d'abord, puis seulement retire les modifications de la copie
//! de travail (`git apply -R` pour des blocs, `git restore` pour un fichier entier) : rien ne se
//! perd si la seconde étape échoue. La réapplication passe par `git apply`, puis `git apply
//! --3way` si le fichier a bougé entre-temps (conflits marqués, résolus dans la vue de fusion).

use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::git::{Job, JobKind, git, run, run_cmd, spawn};
use crate::gitops::git_dir;
use crate::i18n::{t, tr};

/// Un bloc d'un diff unifié.
#[derive(Clone, Debug, PartialEq)]
pub struct HunkText {
    pub old_start: usize,
    pub old_len: usize,
    pub new_start: usize,
    pub new_len: usize,
    /// Ce qui suit le second `@@` (la fonction englobante).
    pub context: String,
    /// Les lignes, avec leur premier caractère (' ', '+', '-', '\\').
    pub lines: Vec<String>,
}

impl HunkText {
    /// Identifiant du bloc : son contenu, pas sa position (qui bouge quand un bloc au-dessus
    /// change).
    pub fn id(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.lines.hash(&mut h);
        h.finish()
    }

    pub fn added(&self) -> usize {
        self.lines.iter().filter(|l| l.starts_with('+')).count()
    }

    pub fn removed(&self) -> usize {
        self.lines.iter().filter(|l| l.starts_with('-')).count()
    }

    fn header(&self, new_start: usize) -> String {
        let n = |s: usize, l: usize| if l == 1 { format!("{s}") } else { format!("{s},{l}") };
        format!("@@ -{} +{} @@{}", n(self.old_start, self.old_len), n(new_start, self.new_len), self.context)
    }
}

/// Le diff d'un fichier par rapport à HEAD.
#[derive(Clone, Debug, PartialEq)]
pub struct FileDiff {
    pub path: PathBuf,
    /// Les lignes d'en-tête (`diff --git`, `index`, `---`, `+++`…).
    pub head: Vec<String>,
    pub hunks: Vec<HunkText>,
    /// Binaire, nouveau, supprimé ou changement de mode : seulement en entier.
    pub whole_only: bool,
    /// 'M', 'A' (nouveau) ou 'D' (supprimé).
    pub kind: char,
    /// Le texte complet (binaire compris).
    pub text: String,
}

fn parse_range(s: &str) -> (usize, usize) {
    let mut it = s.splitn(2, ',');
    let start = it.next().and_then(|n| n.parse().ok()).unwrap_or(0);
    let len = it.next().map_or(1, |n| n.parse().unwrap_or(0));
    (start, len)
}

impl FileDiff {
    pub fn parse(path: &Path, text: &str) -> Option<Self> {
        if text.trim().is_empty() {
            return None;
        }
        let mut head = Vec::new();
        let mut hunks: Vec<HunkText> = Vec::new();
        for line in text.split_inclusive('\n') {
            let l = line.strip_suffix('\n').unwrap_or(line);
            if let Some(rest) = l.strip_prefix("@@ -") {
                let Some((ranges, ctx)) = rest.split_once(" @@") else { continue };
                let Some((old, new)) = ranges.split_once(" +") else { continue };
                let ((old_start, old_len), (new_start, new_len)) = (parse_range(old), parse_range(new));
                hunks.push(HunkText { old_start, old_len, new_start, new_len, context: ctx.to_string(), lines: Vec::new() });
            } else if let Some(h) = hunks.last_mut() {
                h.lines.push(l.to_string());
            } else {
                head.push(l.to_string());
            }
        }
        let has = |p: &str| head.iter().any(|h| h.starts_with(p));
        let kind = if has("new file mode") {
            'A'
        } else if has("deleted file mode") {
            'D'
        } else {
            'M'
        };
        let binary = has("GIT binary patch") || has("Binary files");
        let whole_only = binary || kind != 'M' || has("old mode") || hunks.is_empty();
        Some(Self { path: path.to_path_buf(), head, hunks, whole_only, kind, text: text.to_string() })
    }

    /// Le patch des blocs gardés : à appliquer sur HEAD (`worktree` faux : les débuts du côté
    /// nouveau sont recalculés sans les blocs écartés) ou à retirer de la copie de travail par
    /// `git apply -R` (`worktree` vrai : positions d'origine). None : aucun bloc gardé.
    pub fn patch(&self, keep: &dyn Fn(&HunkText) -> bool, worktree: bool) -> Option<String> {
        if self.whole_only || self.hunks.iter().all(keep) {
            return Some(self.text.clone());
        }
        let mut out = String::new();
        for h in &self.head {
            out.push_str(h);
            out.push('\n');
        }
        let mut delta: isize = 0;
        let mut any = false;
        for h in &self.hunks {
            if !keep(h) {
                continue;
            }
            any = true;
            let new_start = if worktree {
                h.new_start
            } else {
                let mut s = h.old_start as isize + delta;
                if h.old_len == 0 {
                    s += 1;
                }
                if h.new_len == 0 {
                    s -= 1;
                }
                s.max(0) as usize
            };
            delta += h.new_len as isize - h.old_len as isize;
            out.push_str(&h.header(new_start));
            out.push('\n');
            for l in &h.lines {
                out.push_str(l);
                out.push('\n');
            }
        }
        any.then_some(out)
    }
}

/// `git diff` lisible par `git apply`, quels que soient les réglages de l'utilisateur.
fn diff_cmd(top: &Path) -> Command {
    let mut c = git(top);
    c.args(["-c", "core.quotePath=false", "-c", "diff.noprefix=false", "-c", "diff.mnemonicPrefix=false", "diff", "--binary", "--no-color", "--no-ext-diff", "--no-renames", "--src-prefix=a/", "--dst-prefix=b/", "-U3"]);
    c
}

/// Le diff d'un fichier (chemin relatif au dépôt) par rapport à HEAD ; un fichier non suivi est
/// comparé à un fichier vide.
pub fn file_diff(top: &Path, path: &Path, untracked: bool) -> Result<Option<FileDiff>, String> {
    let mut c = diff_cmd(top);
    if untracked {
        c.args(["--no-index", "--", "/dev/null"]).arg(path);
    } else {
        c.args(["HEAD", "--"]).arg(path);
    }
    let out = c.output().map_err(|e| tr!("git introuvable : {}", e))?;
    // --no-index : 1 veut dire « des différences ».
    if !out.status.success() && !(untracked && out.status.code() == Some(1)) {
        return Err(String::from_utf8_lossy(&out.stderr).lines().next().unwrap_or("git diff").to_string());
    }
    Ok(FileDiff::parse(path, &String::from_utf8_lossy(&out.stdout)))
}

/// Les diffs de ces fichiers (code porcelain, chemin relatif), dans l'ordre ; les fichiers sans
/// différence sont omis.
pub fn diffs(top: &Path, files: &[(String, PathBuf)]) -> Vec<FileDiff> {
    files.iter().filter_map(|(code, p)| file_diff(top, p, code.trim() == "??").ok().flatten()).collect()
}

/// Ce qu'on garde d'un fichier : tout, sauf les blocs écartés (par identifiant).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Sel {
    pub path: PathBuf,
    pub untracked: bool,
    pub exclude: HashSet<u64>,
}

/// Un fichier choisi : son diff, le patch à appliquer sur HEAD, celui à retirer de la copie de
/// travail, et s'il est pris en entier.
struct Part {
    diff: FileDiff,
    forward: String,
    reverse: String,
    whole: bool,
}

fn build(top: &Path, sel: &[Sel]) -> Result<Vec<Part>, String> {
    let mut parts = Vec::new();
    for s in sel {
        let Some(diff) = file_diff(top, &s.path, s.untracked)? else { continue };
        let keep = |h: &HunkText| !s.exclude.contains(&h.id());
        let whole = diff.whole_only || diff.hunks.iter().all(keep);
        let (Some(forward), Some(reverse)) = (diff.patch(&keep, false), diff.patch(&keep, true)) else { continue };
        parts.push(Part { diff, forward, reverse, whole });
    }
    Ok(parts)
}

/// `git apply` d'un texte de patch (par l'entrée standard).
fn apply(top: &Path, patch: &str, args: &[&str], env: Option<(&str, &Path)>) -> Result<String, String> {
    use std::io::Write;
    let mut c = git(top);
    c.args(["apply", "--binary", "--whitespace=nowarn"]).args(args).arg("-");
    if let Some((k, v)) = env {
        c.env(k, v);
    }
    let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| tr!("git introuvable : {}", e))?;
    if let Some(mut i) = child.stdin.take() {
        i.write_all(patch.as_bytes()).map_err(|e| e.to_string())?;
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    if out.status.success() {
        Ok(err)
    } else {
        Err(err.lines().find(|l| l.starts_with("error:")).or_else(|| err.lines().next()).unwrap_or("git apply").trim_start_matches("error: ").to_string())
    }
}

/// Une mise de côté.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Shelf {
    #[serde(skip)]
    pub id: String,
    pub name: String,
    /// Secondes depuis 1970.
    pub time: u64,
    pub branch: String,
    pub files: Vec<ShelfFile>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ShelfFile {
    pub path: PathBuf,
    /// Le fichier du patch, dans le dossier de la mise de côté.
    pub patch: String,
    pub kind: char,
    /// Une partie des blocs seulement.
    pub partial: bool,
}

pub fn shelf_root(top: &Path) -> PathBuf {
    git_dir(top).join("tenet-shelf")
}

/// Les mises de côté, la plus récente d'abord.
pub fn list(top: &Path) -> Vec<Shelf> {
    let Ok(rd) = std::fs::read_dir(shelf_root(top)) else { return Vec::new() };
    let mut v: Vec<Shelf> = rd
        .flatten()
        .filter_map(|e| {
            let text = std::fs::read_to_string(e.path().join("meta.json")).ok()?;
            let mut s: Shelf = serde_json::from_str(&text).ok()?;
            s.id = e.file_name().to_string_lossy().into_owned();
            Some(s)
        })
        .collect();
    v.sort_by(|a, b| b.time.cmp(&a.time).then(b.id.cmp(&a.id)));
    v
}

/// Le texte du patch d'un fichier mis de côté.
pub fn patch_text(top: &Path, shelf: &Shelf, f: &ShelfFile) -> String {
    std::fs::read_to_string(shelf_root(top).join(&shelf.id).join(&f.patch)).unwrap_or_default()
}

fn write_meta(top: &Path, s: &Shelf) -> Result<(), String> {
    let text = serde_json::to_string_pretty(s).map_err(|e| e.to_string())?;
    std::fs::write(shelf_root(top).join(&s.id).join("meta.json"), text).map_err(|e| e.to_string())
}

/// Met de côté ces modifications (fichiers entiers ou blocs) sous ce nom, et les retire de la
/// copie de travail.
pub fn shelve_now(top: &Path, name: &str, sel: &[Sel]) -> Result<String, String> {
    let parts = build(top, sel)?;
    if parts.is_empty() {
        return Err(t("Aucune modification à mettre de côté").to_string());
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let id = format!("{}", now.as_millis());
    let dir = shelf_root(top).join(&id);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut shelf = Shelf {
        id: id.clone(),
        name: if name.trim().is_empty() { tr!("Mise de côté du {}", crate::history::format_ms(now.as_millis() as u64, true)) } else { name.trim().to_string() },
        time: now.as_secs(),
        branch: run(top, &["branch", "--show-current"]).unwrap_or_default().trim().to_string(),
        files: Vec::new(),
    };
    for (i, p) in parts.iter().enumerate() {
        let f = format!("{i}.patch");
        std::fs::write(dir.join(&f), &p.forward).map_err(|e| e.to_string())?;
        shelf.files.push(ShelfFile { path: p.diff.path.clone(), patch: f, kind: p.diff.kind, partial: !p.whole });
    }
    write_meta(top, &shelf)?;
    // Les patchs sont écrits : on peut retirer les modifications.
    let mut failed = Vec::new();
    for p in &parts {
        let path = p.diff.path.to_string_lossy().into_owned();
        let r = if !p.whole {
            apply(top, &p.reverse, &["-R"], None).map(|_| ())
        } else if p.diff.kind == 'A' {
            let _ = run(top, &["rm", "-q", "--cached", "-f", "--ignore-unmatch", "--", &path]);
            std::fs::remove_file(top.join(&p.diff.path)).map_err(|e| e.to_string())
        } else {
            run(top, &["restore", "--source=HEAD", "--staged", "--worktree", "--", &path]).map(|_| ())
        };
        if let Err(e) = r {
            failed.push(format!("{path} ({e})"));
        }
    }
    if !failed.is_empty() {
        return Err(tr!("mis de côté, mais pas retiré de la copie de travail : {}", failed.join(", ")));
    }
    Ok(tr!("Mis de côté : « {} » ({} fichier(s))", shelf.name, shelf.files.len()))
}

/// Réapplique une mise de côté, en entier ou ces fichiers seulement ; `remove` retire de la
/// mise de côté ce qui a été réappliqué (et la mise de côté, vide).
pub fn unshelve_now(top: &Path, id: &str, only: Option<&[PathBuf]>, remove: bool) -> Result<String, String> {
    let Some(mut shelf) = list(top).into_iter().find(|s| s.id == id) else { return Err(t("mise de côté introuvable").to_string()) };
    let chosen: Vec<ShelfFile> = shelf.files.iter().filter(|f| only.is_none_or(|o| o.contains(&f.path))).cloned().collect();
    if chosen.is_empty() {
        return Err(t("Aucun fichier choisi").to_string());
    }
    let patch: String = chosen.iter().map(|f| patch_text(top, &shelf, f)).collect();
    let mut how = t("Réappliqué").to_string();
    if apply(top, &patch, &[], None).is_err() {
        // Le fichier a changé depuis : fusion à trois voies, conflits marqués dans le fichier.
        match apply(top, &patch, &["--3way"], None) {
            Ok(_) => {}
            Err(e) if !crate::gitops::conflicts(top).is_empty() => how = tr!("Réappliqué avec des conflits à résoudre ({})", e),
            Err(e) => return Err(e),
        }
    }
    let dir = shelf_root(top).join(id);
    if remove {
        for f in &chosen {
            let _ = std::fs::remove_file(dir.join(&f.patch));
        }
        shelf.files.retain(|f| !chosen.contains(f));
        if shelf.files.is_empty() {
            let _ = std::fs::remove_dir_all(&dir);
        } else {
            write_meta(top, &shelf)?;
        }
    }
    Ok(tr!("{} : « {} », {} fichier(s)", how, shelf.name, chosen.len()))
}

pub fn delete_now(top: &Path, id: &str) -> Result<String, String> {
    if id.is_empty() || id.contains(['/', '\\', '.']) {
        return Err(t("mise de côté introuvable").to_string());
    }
    std::fs::remove_dir_all(shelf_root(top).join(id)).map_err(|e| e.to_string())?;
    Ok(t("Mise de côté supprimée").to_string())
}

/// Valide seulement ces blocs : appliqués à un index temporaire tiré de HEAD, validés depuis
/// lui. L'index et la copie de travail de l'utilisateur ne bougent pas, sauf l'index des
/// fichiers validés, remis sur le nouveau HEAD (le reste de leurs modifications reste à valider).
pub fn commit_partial_now(top: &Path, sel: &[Sel], message: &str, amend: bool) -> Result<String, String> {
    let parts = build(top, sel)?;
    if parts.is_empty() {
        return Err(t("Cochez au moins un fichier à valider").to_string());
    }
    let patch: String = parts.iter().map(|p| p.forward.as_str()).collect();
    let index = git_dir(top).join("tenet-index");
    let _ = std::fs::remove_file(&index);
    let has_head = run(top, &["rev-parse", "--verify", "--quiet", "HEAD"]).is_ok();
    let in_tmp = |args: &[&str]| run_cmd(git(top).env("GIT_INDEX_FILE", &index).args(args));
    let r = (|| {
        in_tmp(if has_head { &["read-tree", "HEAD"] } else { &["read-tree", "--empty"] })?;
        apply(top, &patch, &["--cached"], Some(("GIT_INDEX_FILE", &index)))?;
        let mut args = vec!["commit", "-q", "-m", message];
        if amend {
            args.push("--amend");
        }
        in_tmp(&args)
    })();
    let _ = std::fs::remove_file(&index);
    r?;
    let mut reset = vec!["reset".to_string(), "-q".into(), "--".into()];
    reset.extend(parts.iter().map(|p| p.diff.path.to_string_lossy().into_owned()));
    let _ = run(top, &reset.iter().map(String::as_str).collect::<Vec<_>>());
    let head = run(top, &["log", "-1", "--format=%h %s"]).unwrap_or_default();
    Ok(tr!("Validé : {}", head.trim()))
}

pub fn shelve(ctx: &egui::Context, top: &Path, name: String, sel: Vec<Sel>) -> Job {
    let top = top.to_path_buf();
    spawn(ctx, JobKind::Shelve, t("Mise de côté…").to_string(), move || shelve_now(&top, &name, &sel))
}

pub fn unshelve(ctx: &egui::Context, top: &Path, id: String, only: Option<Vec<PathBuf>>, remove: bool) -> Job {
    let top = top.to_path_buf();
    spawn(ctx, JobKind::Shelve, t("Réapplication…").to_string(), move || unshelve_now(&top, &id, only.as_deref(), remove))
}

pub fn commit_partial(ctx: &egui::Context, top: &Path, sel: Vec<Sel>, message: String, amend: bool, push: bool) -> Job {
    let top = top.to_path_buf();
    let label = if push { t("Validation et envoi…") } else { t("Validation…") }.to_string();
    spawn(ctx, JobKind::Commit, label, move || {
        let done = commit_partial_now(&top, &sel, &message, amend)?;
        if push { crate::git::push_now(&top).map(|p| format!("{done}  ·  {p}")).map_err(|e| tr!("commit fait, mais l'envoi a échoué : {}", e)) } else { Ok(done) }
    })
}

/// Une mise de côté git (stash) : son diff, pour la même liste.
pub fn stash_diff(top: &Path, name: &str) -> String {
    let mut c = git(top);
    c.args(["-c", "core.quotePath=false", "stash", "show", "-p", "--include-untracked", "--no-color", "--no-ext-diff", name]);
    c.output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
}

/// Retire une mise de côté git (`git stash drop`).
pub fn stash_drop(ctx: &egui::Context, top: &Path, name: String) -> Job {
    let top = top.to_path_buf();
    spawn(ctx, JobKind::Stash, t("Suppression…").to_string(), move || run(&top, &["stash", "drop", &name]).map(|_| t("Mise de côté supprimée").to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gitops::tests::{commit, repo};

    fn lines(n: usize, change: &[(usize, &str)]) -> String {
        (1..=n).map(|i| change.iter().find(|c| c.0 == i).map_or(format!("ligne {i}\n"), |c| format!("{}\n", c.1))).collect()
    }

    fn sel(d: &Path, path: &str, untracked: bool, exclude: &[u64]) -> Sel {
        let _ = d;
        Sel { path: PathBuf::from(path), untracked, exclude: exclude.iter().copied().collect() }
    }

    #[test]
    fn parses_hunks_and_rebuilds_a_partial_patch() {
        let d = repo("parse");
        commit(&d, "f.txt", &lines(40, &[]), "init");
        std::fs::write(d.join("f.txt"), lines(40, &[(3, "trois"), (35, "trente-cinq")])).unwrap();
        let f = file_diff(&d, Path::new("f.txt"), false).unwrap().unwrap();
        assert_eq!(f.hunks.len(), 2);
        assert!(!f.whole_only);
        assert_eq!((f.hunks[1].added(), f.hunks[1].removed()), (1, 1));
        let first = f.hunks[0].id();
        // Sans le premier bloc : le second seul, appliqué à HEAD.
        let p = f.patch(&|h| h.id() != first, false).unwrap();
        assert!(p.contains("@@ -32,7 +32,7 @@") && !p.contains("trois"), "{p}");
        // Une insertion seule (pas de ligne retirée) décale les débuts du côté nouveau.
        std::fs::write(d.join("f.txt"), lines(40, &[(3, "ligne 3\nnouvelle"), (35, "trente-cinq")])).unwrap();
        let f = file_diff(&d, Path::new("f.txt"), false).unwrap().unwrap();
        assert_eq!(f.hunks[1].new_start, 33);
        let second_only = f.patch(&|h| h.id() != f.hunks[0].id(), false).unwrap();
        assert!(second_only.contains("@@ -32,7 +32,7 @@"), "{second_only}");
        // Un fichier non suivi : en entier seulement.
        std::fs::write(d.join("n.txt"), "n\n").unwrap();
        let n = file_diff(&d, Path::new("n.txt"), true).unwrap().unwrap();
        assert!(n.whole_only && n.kind == 'A');
        assert!(n.text.starts_with("diff --git a/n.txt b/n.txt"), "{}", n.text);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Un bloc d'un fichier et un fichier non suivi mis de côté ; réapplication du fichier
    /// modifié seul, puis du reste : la mise de côté disparaît.
    #[test]
    fn shelve_hunks_then_unshelve_in_part() {
        let d = repo("shelf");
        commit(&d, "f.txt", &lines(40, &[]), "init");
        commit(&d, "gone.txt", "g\n", "g");
        let edited = lines(40, &[(3, "trois"), (35, "trente-cinq")]);
        std::fs::write(d.join("f.txt"), &edited).unwrap();
        std::fs::write(d.join("n.txt"), "nouveau\n").unwrap();
        std::fs::remove_file(d.join("gone.txt")).unwrap();
        let f = file_diff(&d, Path::new("f.txt"), false).unwrap().unwrap();
        let first = f.hunks[0].id();
        let m = shelve_now(&d, "essai", &[sel(&d, "f.txt", false, &[first]), sel(&d, "n.txt", true, &[]), sel(&d, "gone.txt", false, &[])]).unwrap();
        assert!(m.contains("essai"), "{m}");
        // Le premier bloc reste, le second est parti ; le nouveau fichier aussi ; le supprimé est revenu.
        assert_eq!(std::fs::read_to_string(d.join("f.txt")).unwrap(), lines(40, &[(3, "trois")]));
        assert!(!d.join("n.txt").exists());
        assert!(d.join("gone.txt").exists());
        let shelves = list(&d);
        assert_eq!(shelves.len(), 1);
        assert_eq!(shelves[0].name, "essai");
        assert_eq!(shelves[0].files.iter().map(|f| (f.path.to_str().unwrap(), f.kind, f.partial)).collect::<Vec<_>>(), [("f.txt", 'M', true), ("n.txt", 'A', false), ("gone.txt", 'D', false)]);
        assert!(patch_text(&d, &shelves[0], &shelves[0].files[0]).contains("+trente-cinq"));
        // Réapplication partielle : f.txt seul.
        unshelve_now(&d, &shelves[0].id, Some(&[PathBuf::from("f.txt")]), true).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("f.txt")).unwrap(), edited);
        assert!(!d.join("n.txt").exists());
        assert_eq!(list(&d)[0].files.len(), 2);
        // Le reste.
        unshelve_now(&d, &shelves[0].id, None, true).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("n.txt")).unwrap(), "nouveau\n");
        assert!(!d.join("gone.txt").exists());
        assert!(list(&d).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Le fichier a bougé depuis la mise de côté : `--3way` réapplique quand même.
    #[test]
    fn unshelve_after_the_file_moved_on() {
        let d = repo("shelf3");
        commit(&d, "f.txt", &lines(40, &[]), "init");
        std::fs::write(d.join("f.txt"), lines(40, &[(35, "trente-cinq")])).unwrap();
        shelve_now(&d, "", &[sel(&d, "f.txt", false, &[])]).unwrap();
        let s = list(&d);
        assert!(s[0].name.starts_with("Mise de côté du"), "{}", s[0].name);
        commit(&d, "f.txt", &lines(40, &[(2, "deux")]), "autre");
        std::fs::write(d.join("f.txt"), lines(40, &[(1, "un"), (2, "deux")])).unwrap();
        unshelve_now(&d, &s[0].id, None, false).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("f.txt")).unwrap(), lines(40, &[(1, "un"), (2, "deux"), (35, "trente-cinq")]));
        // Gardée (remove faux), puis supprimée.
        assert_eq!(list(&d).len(), 1);
        delete_now(&d, &s[0].id).unwrap();
        assert!(list(&d).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn commit_only_some_hunks() {
        let d = repo("partial");
        commit(&d, "f.txt", &lines(40, &[]), "init");
        let edited = lines(40, &[(3, "trois"), (35, "trente-cinq")]);
        std::fs::write(d.join("f.txt"), &edited).unwrap();
        std::fs::write(d.join("n.txt"), "n\n").unwrap();
        std::fs::write(d.join("other.txt"), "o\n").unwrap();
        run(&d, &["add", "other.txt"]).unwrap();
        let f = file_diff(&d, Path::new("f.txt"), false).unwrap().unwrap();
        let second = f.hunks[1].id();
        commit_partial_now(&d, &[sel(&d, "f.txt", false, &[second]), sel(&d, "n.txt", true, &[])], "premier bloc", false).unwrap();
        assert_eq!(run(&d, &["show", "HEAD:f.txt"]).unwrap(), lines(40, &[(3, "trois")]));
        assert_eq!(run(&d, &["show", "HEAD:n.txt"]).unwrap(), "n\n");
        // Rien d'autre dans le commit, la copie de travail intacte, other.txt toujours indexé.
        assert_eq!(run(&d, &["show", "--name-only", "--format=", "HEAD"]).unwrap().trim(), "f.txt\nn.txt");
        assert_eq!(std::fs::read_to_string(d.join("f.txt")).unwrap(), edited);
        let st = run(&d, &["status", "--porcelain"]).unwrap();
        assert!(st.contains(" M f.txt") && st.contains("A  other.txt"), "{st}");
        let _ = std::fs::remove_dir_all(&d);
    }
}
