//! Opérations git avancées, comme dans IntelliJ : rebase interactif, cherry-pick, revert, et
//! l'opération en cours (rebase arrêté sur un conflit ou pour modifier un commit) avec ses
//! suites « Continuer », « Passer », « Abandonner ».
//!
//! Le rebase interactif passe par `git rebase -i`, sans aucune fenêtre d'éditeur :
//! - `GIT_SEQUENCE_EDITOR` est un petit script temporaire (`.git/tenet-rebase/seq.sh`) qui
//!   vérifie que git propose bien les commits montrés (même nombre de `pick`), puis écrit à la
//!   place le plan choisi ;
//! - les messages (reword, squash) ne passent pas par `GIT_EDITOR` (qui reste `true` : le
//!   message par défaut est gardé) mais par une ligne `exec git commit --amend -F <fichier>`
//!   placée juste après le commit concerné. C'est plus sûr qu'un éditeur qui devrait deviner,
//!   à chaque appel, de quel commit git lui demande le message : l'ordre et le nombre de ces
//!   appels changent avec les conflits, les `squash` enchaînés et les versions de git ; la ligne
//!   `exec` survit, elle, à un arrêt sur conflit puis « Continuer ».

use std::path::{Path, PathBuf};

use crate::git::{Job, JobKind, git, run, run_cmd, spawn};
use crate::i18n::{t, tr};

/// Le dossier git du dépôt (`.git`, ou celui d'un arbre de travail lié), sans lancer git.
pub fn git_dir(top: &Path) -> PathBuf {
    let dot = top.join(".git");
    if dot.is_file()
        && let Ok(s) = std::fs::read_to_string(&dot)
        && let Some(d) = s.lines().next().and_then(|l| l.strip_prefix("gitdir:"))
    {
        let d = PathBuf::from(d.trim());
        return if d.is_absolute() { d } else { top.join(d) };
    }
    dot
}

/// L'opération qui attend une suite.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Op {
    Rebase,
    CherryPick,
    Revert,
    Merge,
}

impl Op {
    pub fn label(self) -> &'static str {
        match self {
            Op::Rebase => t("Rebase en cours"),
            Op::CherryPick => t("Cherry-pick en cours"),
            Op::Revert => t("Revert en cours"),
            Op::Merge => t("Fusion en cours"),
        }
    }

    fn word(self) -> &'static str {
        match self {
            Op::Rebase => "rebase",
            Op::CherryPick => "cherry-pick",
            Op::Revert => "revert",
            Op::Merge => "merge",
        }
    }
}

/// Où en est l'opération : étape, total, commit où elle s'est arrêtée.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct OpState {
    pub op: Option<Op>,
    pub step: usize,
    pub total: usize,
    /// Le commit en cours (hash court et sujet), s'il est connu.
    pub at: String,
    /// Arrêté pour modifier un commit (« edit ») : pas de conflit, l'utilisateur modifie puis
    /// continue.
    pub editing: bool,
}

/// L'opération en cours dans le dépôt, lue dans `.git` (aucun processus : appelé à chaque
/// relecture de l'état git).
pub fn op_state(top: &Path) -> Option<OpState> {
    let gd = git_dir(top);
    let read = |p: PathBuf| std::fs::read_to_string(p).map(|s| s.trim().to_string()).unwrap_or_default();
    for dir in ["rebase-merge", "rebase-apply"] {
        let d = gd.join(dir);
        if d.is_dir() {
            let (step, total) = if dir == "rebase-merge" { (read(d.join("msgnum")), read(d.join("end"))) } else { (read(d.join("next")), read(d.join("last"))) };
            let stopped = read(d.join("stopped-sha"));
            let editing = d.join("amend").exists() && !gd.join("MERGE_MSG").exists();
            return Some(OpState { op: Some(Op::Rebase), step: step.parse().unwrap_or(0), total: total.parse().unwrap_or(0), at: stopped.chars().take(8).collect(), editing });
        }
    }
    let head = |name: &str| {
        let h = read(gd.join(name));
        (!h.is_empty()).then(|| h.chars().take(8).collect::<String>())
    };
    if let Some(h) = head("CHERRY_PICK_HEAD") {
        return Some(OpState { op: Some(Op::CherryPick), at: h, ..Default::default() });
    }
    if let Some(h) = head("REVERT_HEAD") {
        return Some(OpState { op: Some(Op::Revert), at: h, ..Default::default() });
    }
    if let Some(h) = head("MERGE_HEAD") {
        return Some(OpState { op: Some(Op::Merge), at: h, ..Default::default() });
    }
    // Plusieurs commits choisis : entre deux, le séquenceur garde la suite.
    let todo = read(gd.join("sequencer").join("todo"));
    if !todo.is_empty() {
        let op = if todo.starts_with("revert") { Op::Revert } else { Op::CherryPick };
        return Some(OpState { op: Some(op), ..Default::default() });
    }
    None
}

/// Une action du rebase interactif.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Pick,
    Reword,
    Edit,
    Squash,
    Fixup,
    Drop,
}

impl Action {
    pub const ALL: [Action; 6] = [Action::Pick, Action::Reword, Action::Edit, Action::Squash, Action::Fixup, Action::Drop];

    pub fn word(self) -> &'static str {
        match self {
            Action::Pick => "pick",
            Action::Reword => "reword",
            Action::Edit => "edit",
            Action::Squash => "squash",
            Action::Fixup => "fixup",
            Action::Drop => "drop",
        }
    }

    /// Ce que fait l'action, en clair (infobulle).
    pub fn help(self) -> &'static str {
        match self {
            Action::Pick => t("garder le commit tel quel"),
            Action::Reword => t("garder le commit, changer son message"),
            Action::Edit => t("s'arrêter sur ce commit pour le modifier"),
            Action::Squash => t("fondre dans le commit précédent, messages réunis"),
            Action::Fixup => t("fondre dans le commit précédent, message du précédent"),
            Action::Drop => t("supprimer le commit"),
        }
    }

    /// Le message se modifie-t-il pour cette action ?
    pub fn has_message(self) -> bool {
        matches!(self, Action::Reword | Action::Squash)
    }

    /// Fond le commit dans le précédent.
    pub fn melds(self) -> bool {
        matches!(self, Action::Squash | Action::Fixup)
    }
}

/// Un commit du plan.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub hash: String,
    pub subject: String,
    /// Le message d'origine, complet.
    pub original: String,
    pub action: Action,
    /// Le message voulu (reword, squash).
    pub message: String,
}

/// D'où part le rebase.
#[derive(Clone, Debug, PartialEq)]
pub enum Base {
    /// Les commits depuis celui-ci (compris) jusqu'à HEAD.
    From(String),
    /// La branche courante rejouée sur cette branche.
    Onto(String),
}

/// La base à donner à `git rebase -i` : un commit, ou `None` pour `--root`.
fn upstream(top: &Path, base: &Base) -> Result<Option<String>, String> {
    match base {
        Base::Onto(b) => Ok(Some(b.clone())),
        Base::From(h) => {
            if git(top).args(["merge-base", "--is-ancestor", h, "HEAD"]).status().map(|s| !s.success()).unwrap_or(true) {
                return Err(t("ce commit n'est pas dans l'historique de la branche courante").to_string());
            }
            Ok(run(top, &["rev-parse", "--verify", "--quiet", &format!("{h}^")]).ok().map(|s| s.trim().to_string()))
        }
    }
}

/// Les commits que `git rebase -i` proposera, du plus ancien au plus récent (même sélection
/// que git : sans les fusions, sans ceux déjà présents dans la base).
pub fn items(top: &Path, base: &Base) -> Result<Vec<Item>, String> {
    let up = upstream(top, base)?;
    let mut cmd = git(top);
    cmd.args(["log", "--reverse", "--topo-order", "--no-merges", "--format=%H%x1f%s%x1f%B%x1e"]);
    match &up {
        Some(u) => {
            cmd.args(["--right-only", "--cherry-pick"]).arg(format!("{u}...HEAD"));
        }
        None => {
            cmd.arg("HEAD");
        }
    }
    let out = run_cmd(&mut cmd)?;
    Ok(out
        .split('\x1e')
        .filter_map(|rec| {
            let f: Vec<&str> = rec.trim_start_matches('\n').splitn(3, '\x1f').collect();
            (f.len() == 3).then(|| {
                let original = f[2].trim_end().to_string();
                Item { hash: f[0].to_string(), subject: f[1].to_string(), message: original.clone(), original, action: Action::Pick }
            })
        })
        .collect())
}

/// Le message proposé pour un squash : les messages du premier commit de la chaîne jusqu'à
/// celui-ci, comme git les réunit (les fixup n'apportent pas le leur).
pub fn squash_message(items: &[Item], i: usize) -> String {
    let mut start = i;
    while start > 0 && (items[start].action.melds() || items[start].action == Action::Drop) {
        start -= 1;
    }
    let mut parts = Vec::new();
    for (k, it) in items.iter().enumerate().take(i + 1).skip(start) {
        if it.action == Action::Drop || (it.action == Action::Fixup && k != i) {
            continue;
        }
        let m = if it.action.has_message() && k != i { &it.message } else { &it.original };
        parts.push(m.trim().to_string());
    }
    parts.join("\n\n")
}

/// Un plan refusé avant de lancer git, ou None.
pub fn check(items: &[Item]) -> Option<String> {
    if items.iter().all(|i| i.action == Action::Drop) {
        return Some(t("tous les commits seraient supprimés").to_string());
    }
    if items.iter().find(|i| i.action != Action::Drop).is_some_and(|i| i.action.melds()) {
        return Some(t("le premier commit gardé ne peut pas être fondu dans un précédent (squash, fixup)").to_string());
    }
    if items.iter().any(|i| i.action.has_message() && i.message.trim().is_empty()) {
        return Some(t("un message de commit est vide").to_string());
    }
    None
}

fn sh_quote(p: &Path) -> String {
    // Le chemin vu par le sh de git (sous Windows aussi) : barres obliques.
    let s = p.to_string_lossy().replace('\\', "/");
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Le fichier de plan de `git rebase -i`, et les messages à écrire (fichier, texte) que ses
/// lignes `exec` utilisent.
pub fn todo(items: &[Item], dir: &Path) -> (String, Vec<(PathBuf, String)>) {
    let mut out = String::new();
    let mut msgs = Vec::new();
    let mut amend = |out: &mut String, msg: &str| {
        let f = dir.join(format!("msg-{}", msgs.len() + 1));
        out.push_str(&format!("exec git commit --amend --no-verify --allow-empty -q -F {}\n", sh_quote(&f)));
        msgs.push((f, msg.trim_end().to_string() + "\n"));
    };
    // Le message de la chaîne en cours (le dernier squash), écrit après son dernier commit.
    let mut chain: Option<String> = None;
    for (i, it) in items.iter().enumerate() {
        let subject = it.subject.replace('\n', " ");
        let word = match it.action {
            Action::Reword => "pick",
            Action::Squash => "fixup",
            a => a.word(),
        };
        out.push_str(&format!("{word} {} {subject}\n", it.hash));
        match it.action {
            Action::Reword if it.message.trim() != it.original.trim() => amend(&mut out, &it.message),
            Action::Squash => chain = Some(it.message.clone()),
            _ => {}
        }
        if it.action == Action::Drop {
            continue;
        }
        // Fin de la chaîne : le prochain commit gardé n'est pas fondu dans celui-ci.
        let next = items[i + 1..].iter().find(|n| n.action != Action::Drop);
        if !next.is_some_and(|n| n.action.melds())
            && let Some(m) = chain.take()
        {
            amend(&mut out, &m);
        }
    }
    (out, msgs)
}

/// Lance le rebase interactif avec ce plan. Ok : terminé ou arrêté pour un « edit » (le message
/// le dit) ; Err : refusé, ou arrêté sur un conflit.
pub fn rebase_now(top: &Path, base: &Base, items: &[Item]) -> Result<String, String> {
    if let Some(e) = check(items) {
        return Err(e);
    }
    if op_state(top).is_some() {
        return Err(t("une opération git est déjà en cours : continuez-la ou abandonnez-la d'abord").to_string());
    }
    let up = upstream(top, base)?;
    let dir = git_dir(top).join("tenet-rebase");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let (plan, msgs) = todo(items, &dir);
    for (f, m) in &msgs {
        std::fs::write(f, m).map_err(|e| e.to_string())?;
    }
    let plan_file = dir.join("plan");
    std::fs::write(&plan_file, &plan).map_err(|e| e.to_string())?;
    // Le script vérifie que git propose autant de commits que la fenêtre en montrait : sinon le
    // dépôt a changé entre-temps, et le plan pourrait en oublier un.
    let script = format!(
        "#!/bin/sh\nn=$(grep -cE '^(pick|p) ' \"$1\")\nif [ \"$n\" != \"{n}\" ]; then echo \"tenet: the repository changed ($n commits instead of {n})\" >&2; exit 1; fi\ncat {plan} > \"$1\"\n",
        n = items.len(),
        plan = sh_quote(&plan_file)
    );
    let seq = dir.join("seq.sh");
    std::fs::write(&seq, script).map_err(|e| e.to_string())?;
    let mut cmd = git(top);
    cmd.env("GIT_SEQUENCE_EDITOR", format!("sh {}", sh_quote(&seq)));
    cmd.args(["rebase", "-i", "--autostash", "--no-autosquash"]);
    match &up {
        Some(u) => cmd.arg(u),
        None => cmd.arg("--root"),
    };
    finish(top, run_cmd(&mut cmd), t("Rebase terminé"))
}

/// Après une commande qui peut s'arrêter : terminé, arrêté pour un « edit », ou conflit.
fn finish(top: &Path, r: Result<String, String>, done: &str) -> Result<String, String> {
    let state = op_state(top);
    match (r, state) {
        (Ok(_), None) => {
            let _ = std::fs::remove_dir_all(git_dir(top).join("tenet-rebase"));
            Ok(done.to_string())
        }
        (Ok(_), Some(s)) if s.editing => Ok(tr!("Rebase arrêté sur {} : modifiez le commit, puis « Continuer »", s.at)),
        (_, Some(s)) if !conflicts(top).is_empty() => Err(tr!("{} : conflits à résoudre, puis « Continuer »", s.op.map_or("", Op::label))),
        (Ok(m), Some(_)) => Ok(m.lines().last().unwrap_or("").to_string()),
        (Err(e), _) => Err(e),
    }
}

/// Les fichiers en conflit (chemins relatifs au dépôt).
pub fn conflicts(top: &Path) -> Vec<PathBuf> {
    run(top, &["diff", "--name-only", "--diff-filter=U", "-z"]).map(|o| o.split('\0').filter(|p| !p.trim().is_empty()).map(PathBuf::from).collect()).unwrap_or_default()
}

/// La suite d'une opération arrêtée.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Next {
    Continue,
    Skip,
    Abort,
}

pub fn next_now(top: &Path, next: Next) -> Result<String, String> {
    let Some(state) = op_state(top) else { return Err(t("aucune opération git en cours").to_string()) };
    let op = state.op.unwrap_or(Op::Rebase);
    if next == Next::Continue && !conflicts(top).is_empty() {
        return Err(t("des fichiers sont encore en conflit : résolvez-les d'abord").to_string());
    }
    let r = match (op, next) {
        // Une fusion se conclut par un commit (message préparé par git).
        (Op::Merge, Next::Continue) => run(top, &["commit", "--no-edit"]),
        (Op::Merge, Next::Skip) => return Err(t("une fusion ne se passe pas : continuez ou abandonnez").to_string()),
        (op, n) => run(top, &[op.word(), match n {
            Next::Continue => "--continue",
            Next::Skip => "--skip",
            Next::Abort => "--abort",
        }]),
    };
    if next == Next::Abort {
        let _ = std::fs::remove_dir_all(git_dir(top).join("tenet-rebase"));
        return r.map(|_| tr!("{} : abandonné, tout est revenu comme avant", op.label()));
    }
    let done = match op {
        Op::Rebase => t("Rebase terminé"),
        Op::CherryPick => t("Cherry-pick terminé"),
        Op::Revert => t("Revert terminé"),
        Op::Merge => t("Fusion terminée"),
    };
    finish(top, r, done)
}

/// Commits de fusion parmi ceux-ci : il faut alors dire quel parent suivre (`-m 1`).
fn any_merge(top: &Path, hashes: &[String]) -> bool {
    hashes.iter().any(|h| run(top, &["rev-list", "--no-walk", "--min-parents=2", h]).is_ok_and(|o| !o.trim().is_empty()))
}

/// Applique ces commits sur la branche courante, du plus ancien au plus récent.
pub fn cherry_pick_now(top: &Path, hashes: &[String]) -> Result<String, String> {
    if op_state(top).is_some() {
        return Err(t("une opération git est déjà en cours : continuez-la ou abandonnez-la d'abord").to_string());
    }
    let mut args = vec!["cherry-pick".to_string()];
    if any_merge(top, hashes) {
        args.extend(["-m".into(), "1".into()]);
    }
    args.extend(hashes.iter().cloned());
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    finish(top, run(top, &args), &tr!("Cherry-pick : {} commit(s) appliqué(s)", hashes.len()))
}

/// Un commit qui défait celui-ci.
pub fn revert_now(top: &Path, hash: &str) -> Result<String, String> {
    if op_state(top).is_some() {
        return Err(t("une opération git est déjà en cours : continuez-la ou abandonnez-la d'abord").to_string());
    }
    let h = hash.to_string();
    let mut args = vec!["revert", "--no-edit"];
    if any_merge(top, std::slice::from_ref(&h)) {
        args.extend(["-m", "1"]);
    }
    args.push(hash);
    finish(top, run(top, &args), &tr!("Revert de {} fait", &hash[..hash.len().min(8)]))
}

pub fn rebase(ctx: &egui::Context, top: &Path, base: Base, items: Vec<Item>) -> Job {
    let top = top.to_path_buf();
    spawn(ctx, JobKind::Sequence, t("Rebase…").to_string(), move || rebase_now(&top, &base, &items))
}

pub fn cherry_pick(ctx: &egui::Context, top: &Path, hashes: Vec<String>) -> Job {
    let top = top.to_path_buf();
    spawn(ctx, JobKind::Sequence, t("Cherry-pick…").to_string(), move || cherry_pick_now(&top, &hashes))
}

pub fn revert(ctx: &egui::Context, top: &Path, hash: String) -> Job {
    let top = top.to_path_buf();
    spawn(ctx, JobKind::Sequence, t("Revert…").to_string(), move || revert_now(&top, &hash))
}

pub fn next(ctx: &egui::Context, top: &Path, n: Next) -> Job {
    let top = top.to_path_buf();
    let label = match n {
        Next::Continue => t("Poursuite…"),
        Next::Skip => t("Commit passé…"),
        Next::Abort => t("Abandon…"),
    };
    spawn(ctx, JobKind::Sequence, label.to_string(), move || next_now(&top, n))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Un dépôt temporaire, propre aux tests (jamais celui de Tenet).
    pub(crate) fn repo(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tenet-gitops-{tag}-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&d).unwrap();
        for args in [&["init", "-q", "-b", "main"][..], &["config", "user.email", "t@example.invalid"], &["config", "user.name", "T"], &["config", "commit.gpgsign", "false"], &["config", "core.hooksPath", "/dev/null"]] {
            run(&d, args).unwrap();
        }
        d
    }

    pub(crate) fn commit(d: &Path, file: &str, text: &str, msg: &str) {
        std::fs::write(d.join(file), text).unwrap();
        run(d, &["add", "-A"]).unwrap();
        run(d, &["commit", "-qm", msg]).unwrap();
    }

    fn subjects(d: &Path) -> Vec<String> {
        run(d, &["log", "--reverse", "--format=%s"]).unwrap().lines().map(str::to_string).collect()
    }

    fn base_repo(tag: &str) -> PathBuf {
        let d = repo(tag);
        commit(&d, "a.txt", "a\n", "init");
        commit(&d, "b.txt", "b\n", "B");
        commit(&d, "c.txt", "c\n", "C");
        commit(&d, "d.txt", "d\n", "D");
        d
    }

    fn hash(d: &Path, rev: &str) -> String {
        run(d, &["rev-parse", rev]).unwrap().trim().to_string()
    }

    #[test]
    fn todo_turns_squash_and_reword_into_exec() {
        let it = |h: &str, a: Action, m: &str| Item { hash: h.into(), subject: h.into(), original: h.into(), action: a, message: m.into() };
        let dir = Path::new("/tmp/x");
        let (plan, msgs) = todo(&[it("a", Action::Reword, "A2"), it("b", Action::Squash, "AB"), it("c", Action::Drop, ""), it("d", Action::Fixup, ""), it("e", Action::Edit, "e")], dir);
        assert_eq!(
            plan,
            "pick a a\nexec git commit --amend --no-verify --allow-empty -q -F '/tmp/x/msg-1'\nfixup b b\ndrop c c\nfixup d d\nexec git commit --amend --no-verify --allow-empty -q -F '/tmp/x/msg-2'\nedit e e\n"
        );
        assert_eq!(msgs, vec![(dir.join("msg-1"), "A2\n".to_string()), (dir.join("msg-2"), "AB\n".to_string())]);
        // Le premier commit gardé ne peut pas être fondu.
        assert!(check(&[it("a", Action::Drop, ""), it("b", Action::Fixup, "")]).is_some());
        assert!(check(&[it("a", Action::Pick, ""), it("b", Action::Fixup, "")]).is_none());
    }

    #[test]
    fn rebase_reorders_squashes_drops_and_rewords() {
        let d = base_repo("plan");
        let mut items = items(&d, &Base::From(hash(&d, "HEAD~2"))).unwrap();
        assert_eq!(items.iter().map(|i| i.subject.as_str()).collect::<Vec<_>>(), ["B", "C", "D"]);
        // D avant C, C reformulé ; B fondu dans… rien : il reste en tête.
        items.swap(1, 2);
        items[0].action = Action::Reword;
        items[0].message = "B reformulé\n\ncorps".into();
        items[2].action = Action::Drop;
        rebase_now(&d, &Base::From(hash(&d, "HEAD~2")), &items).unwrap();
        assert_eq!(subjects(&d), ["init", "B reformulé", "D"]);
        assert_eq!(run(&d, &["log", "-1", "--format=%B", "HEAD~1"]).unwrap().trim(), "B reformulé\n\ncorps");
        assert!(!d.join("c.txt").exists());
        assert!(op_state(&d).is_none());
        // Squash de D dans B, message réuni et modifié.
        let mut items = items_from(&d, "HEAD~1");
        items[1].action = Action::Squash;
        assert_eq!(squash_message(&items, 1), "B reformulé\n\ncorps\n\nD");
        items[1].message = "B et D".into();
        rebase_now(&d, &Base::From(hash(&d, "HEAD~1")), &items).unwrap();
        assert_eq!(subjects(&d), ["init", "B et D"]);
        assert!(d.join("d.txt").exists() && d.join("b.txt").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    fn items_from(d: &Path, rev: &str) -> Vec<Item> {
        items(d, &Base::From(hash(d, rev))).unwrap()
    }

    #[test]
    fn rebase_root_and_fixup() {
        let d = base_repo("root");
        let mut items = items_from(&d, "HEAD~3");
        assert_eq!(items.len(), 4, "depuis le premier commit : --root");
        items[3].action = Action::Fixup;
        rebase_now(&d, &Base::From(hash(&d, "HEAD~3")), &items).unwrap();
        assert_eq!(subjects(&d), ["init", "B", "C"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Deux branches qui changent la même ligne : le rebase s'arrête sur le conflit ; résolu,
    /// « Continuer » le termine. Un second essai est abandonné : tout revient comme avant.
    #[test]
    fn rebase_conflict_then_continue_and_abort() {
        let d = repo("conflict");
        commit(&d, "f.txt", "base\n", "init");
        run(&d, &["switch", "-qc", "topic"]).unwrap();
        commit(&d, "f.txt", "topic\n", "T1");
        commit(&d, "g.txt", "g\n", "T2");
        run(&d, &["switch", "-q", "main"]).unwrap();
        commit(&d, "f.txt", "main\n", "M1");
        run(&d, &["switch", "-q", "topic"]).unwrap();
        let before = hash(&d, "HEAD");
        let mut items = items(&d, &Base::Onto("main".into())).unwrap();
        assert_eq!(items.len(), 2);
        items[1].action = Action::Reword;
        items[1].message = "T2 renommé".into();
        assert!(rebase_now(&d, &Base::Onto("main".into()), &items).is_err());
        let st = op_state(&d).unwrap();
        assert_eq!(st.op, Some(Op::Rebase));
        assert_eq!((st.step, st.total), (1, 3), "pick, pick, exec");
        assert_eq!(conflicts(&d), [PathBuf::from("f.txt")]);
        // Continuer sans résoudre : refusé.
        assert!(next_now(&d, Next::Continue).is_err());
        std::fs::write(d.join("f.txt"), "résolu\n").unwrap();
        run(&d, &["add", "f.txt"]).unwrap();
        next_now(&d, Next::Continue).unwrap();
        assert!(op_state(&d).is_none());
        assert_eq!(subjects(&d), ["init", "M1", "T1", "T2 renommé"]);
        // Abandon : HEAD revient.
        run(&d, &["reset", "-q", "--hard", &before]).unwrap();
        let items = super::items(&d, &Base::Onto("main".into())).unwrap();
        assert!(rebase_now(&d, &Base::Onto("main".into()), &items).is_err());
        next_now(&d, Next::Abort).unwrap();
        assert!(op_state(&d).is_none());
        assert_eq!(hash(&d, "HEAD"), before);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn edit_stops_then_continues() {
        let d = base_repo("edit");
        let mut items = items_from(&d, "HEAD~1");
        items[0].action = Action::Edit;
        rebase_now(&d, &Base::From(hash(&d, "HEAD~1")), &items).unwrap();
        assert!(op_state(&d).unwrap().editing);
        std::fs::write(d.join("c.txt"), "c modifié\n").unwrap();
        run(&d, &["commit", "-qa", "--amend", "--no-edit"]).unwrap();
        next_now(&d, Next::Continue).unwrap();
        assert!(op_state(&d).is_none());
        assert_eq!(run(&d, &["show", "HEAD~1:c.txt"]).unwrap(), "c modifié\n");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cherry_pick_and_revert() {
        let d = repo("pick");
        commit(&d, "f.txt", "base\n", "init");
        run(&d, &["switch", "-qc", "topic"]).unwrap();
        commit(&d, "a.txt", "a\n", "A");
        commit(&d, "b.txt", "b\n", "B");
        commit(&d, "f.txt", "topic\n", "F");
        let (a, b, f) = (hash(&d, "HEAD~2"), hash(&d, "HEAD~1"), hash(&d, "HEAD"));
        run(&d, &["switch", "-q", "main"]).unwrap();
        cherry_pick_now(&d, &[a.clone(), b]).unwrap();
        assert_eq!(subjects(&d), ["init", "A", "B"]);
        // Revert de A.
        let a2 = hash(&d, "HEAD~1");
        revert_now(&d, &a2).unwrap();
        assert!(!d.join("a.txt").exists());
        // Conflit : f.txt changé des deux côtés, puis « Passer ».
        commit(&d, "f.txt", "main\n", "M");
        assert!(cherry_pick_now(&d, std::slice::from_ref(&f)).is_err());
        assert_eq!(op_state(&d).unwrap().op, Some(Op::CherryPick));
        next_now(&d, Next::Skip).unwrap();
        assert!(op_state(&d).is_none());
        assert_eq!(std::fs::read_to_string(d.join("f.txt")).unwrap(), "main\n");
        let _ = std::fs::remove_dir_all(&d);
    }
}
