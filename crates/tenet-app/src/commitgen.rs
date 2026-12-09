//! Le message de commit écrit par le modèle local, à partir des fichiers cochés : leur diff
//! (et le début des fichiers nouveaux), et les derniers messages du dépôt pour en reprendre le
//! style et la langue. Le texte arrive au fil de la génération dans la zone du message.
//!
//! Un modèle « instruct » (un .gguf dont le nom contient « instruct », dans le dossier des
//! modèles, ou le réglage `commit_model`) résume vraiment ; à défaut, le modèle de
//! l'autocomplétion continue un `git commit -m "` après le diff, plus sommaire.

use std::net::{SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::i18n::t;

#[derive(Default)]
struct State {
    text: String,
    done: bool,
    error: Option<String>,
    /// Ce qui se passe avant le premier mot : « chargement du modèle… ».
    phase: String,
}

pub struct CommitGen {
    shared: Arc<Mutex<State>>,
    cancel: Arc<AtomicBool>,
    pub started: Instant,
}

impl Drop for CommitGen {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

impl CommitGen {
    /// (texte reçu, terminé, erreur, étape en cours).
    pub fn poll(&self) -> (String, bool, Option<String>, String) {
        let s = self.shared.lock().unwrap();
        (s.text.clone(), s.done, s.error.clone(), s.phase.clone())
    }
}

fn git(top: &Path, args: &[&str]) -> String {
    Command::new("git").arg("-C").arg(top).args(args).env("LC_ALL", "C").output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
}

/// Les modèles « instruct » du dossier des modèles, le plus petit d'abord (le plus rapide).
pub fn instruct_model(setting: &str) -> Option<PathBuf> {
    if !setting.trim().is_empty() {
        return Some(PathBuf::from(setting.trim())).filter(|p| p.is_file());
    }
    let dir = crate::ai::default_model().parent()?.to_path_buf();
    let mut found: Vec<(u64, PathBuf)> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "gguf") && p.file_name().is_some_and(|n| n.to_string_lossy().to_lowercase().contains("instruct")))
        .map(|p| (std::fs::metadata(&p).map_or(u64::MAX, |m| m.len()), p))
        .collect();
    found.sort();
    found.into_iter().next().map(|(_, p)| p)
}

/// Le diff des fichiers retenus : (résumé --stat, patch), le patch coupé à `max` caractères.
fn changes(top: &Path, files: &[(String, PathBuf)], max: usize) -> (String, String) {
    let has_head = !git(top, &["rev-parse", "--verify", "-q", "HEAD"]).trim().is_empty();
    let tracked: Vec<String> = files.iter().filter(|(c, _)| !c.contains('?')).map(|(_, r)| r.to_string_lossy().into_owned()).collect();
    let base = if has_head { "HEAD" } else { "--cached" };
    let mut stat = String::new();
    let mut patch = String::new();
    // Chaque fichier a sa part du budget : avec beaucoup de fichiers, le diff entier coupé
    // net ne montrait que les premiers, et le modèle brodait sur le reste.
    let n = files.len().max(1);
    let share = (max / n).max(350);
    let mut chunks: Vec<String> = Vec::new();
    if !tracked.is_empty() {
        let mut a = vec!["diff", base, "--stat=100", "--"];
        a.extend(tracked.iter().map(String::as_str));
        stat = git(top, &a);
        let mut a = vec!["diff", base, "-U1", "--no-color", "--"];
        a.extend(tracked.iter().map(String::as_str));
        let full = git(top, &a);
        for c in full.split("\ndiff --git ").filter(|c| !c.trim().is_empty()) {
            // Sans les lignes d'en-tête inutiles (index, mode) : place au contenu.
            let body: String = c.lines().filter(|l| !l.starts_with("index ") && !l.starts_with("diff --git") && !l.starts_with("--- ") && !l.contains("mode ")).map(|l| format!("{l}\n")).collect();
            chunks.push(body);
        }
    }
    for (_, rel) in files.iter().filter(|(c, _)| c.contains('?')) {
        stat.push_str(&format!(" {} (nouveau)\n", rel.display()));
        let head: String = std::fs::read_to_string(top.join(rel)).unwrap_or_default().lines().take(30).map(|l| format!("+{l}\n")).collect();
        chunks.push(format!("+++ b/{} (nouveau fichier)\n{head}", rel.display()));
    }
    for c in chunks {
        if patch.len() >= max {
            patch.push_str("[… autres fichiers omis …]\n");
            break;
        }
        let mut cut = c.len().min(share);
        while !c.is_char_boundary(cut) {
            cut -= 1;
        }
        patch.push_str(&c[..cut]);
        if cut < c.len() {
            patch.push_str("[…]\n");
        }
    }
    (stat, patch)
}

/// Le style des derniers messages, en mots : langue et forme « type(portée): ».
fn style_of(recent: &[String]) -> String {
    let n = recent.len().max(1);
    let conventional = recent.iter().filter(|m| m.split_once(": ").is_some_and(|(h, _)| !h.contains(' ') && h.chars().next().is_some_and(char::is_lowercase))).count() * 2 > n;
    let french = recent.iter().filter(|m| {
        let l = format!(" {} ", m.to_lowercase());
        [" le ", " la ", " les ", " des ", " du ", " de ", " et ", " pour ", " dans ", " une ", " un ", " sur ", " au ", " aux ", " ajoute ", " corrige ", " supprime ", " fusion ", " peaufine ", " correctif ", " remplace "].iter().any(|w| l.contains(w)) || l.contains('é') || l.contains('è') || l.contains('à')
    }).count() * 3 >= n;
    let lang = if french || recent.is_empty() { "en français, verbe à l'indicatif (« Ajoute… », « Corrige… »)" } else { "in English, imperative mood (\"Add…\", \"Fix…\")" };
    if conventional { format!("{lang}, au format « type(portée): résumé » (feat, fix, refactor, chore…)") } else { lang.to_string() }
}

/// Le message reprend-il un ancien sujet ? Plus des deux tiers des mots en commun.
fn copied(msg: &str, old: &str) -> bool {
    let words = |s: &str| s.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| w.len() > 2).map(str::to_string).collect::<std::collections::HashSet<_>>();
    let (a, b) = (words(msg), words(old));
    !a.is_empty() && a.intersection(&b).count() * 3 > a.len() * 2
}

/// Nettoie la réponse : sans guillemets, balises de code ni préambule.
pub fn tidy(text: &str) -> String {
    let s = text.trim().trim_start_matches("```").trim_start_matches("text").trim().trim_end_matches("```").trim();
    let s = s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let mut s = s.trim_start_matches("- ").trim();
    for p in ["Message de commit (une ligne) :", "Message de commit :", "Commit message:", "Message :", "Résumé :"] {
        s = s.strip_prefix(p).unwrap_or(s).trim();
    }
    s.trim_matches(|c| c == '"' || c == '`' || c == '«' || c == '»').trim().to_string()
}

fn wait_ready(addr: SocketAddr, cancel: &AtomicBool, secs: u64) -> bool {
    let until = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < until {
        if cancel.load(Ordering::SeqCst) {
            return false;
        }
        if crate::ai::healthy(addr) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    false
}

pub fn start(ctx: &egui::Context, top: &Path, files: Vec<(String, PathBuf)>, commit_model: &str, ai_server: &str, ai_model: &str) -> CommitGen {
    let shared = Arc::new(Mutex::new(State { phase: t("lecture des modifications…").into(), ..Default::default() }));
    let cancel = Arc::new(AtomicBool::new(false));
    let (sh, cn, ctx, top) = (shared.clone(), cancel.clone(), ctx.clone(), top.to_path_buf());
    let instruct = instruct_model(commit_model);
    let base_model = if ai_model.trim().is_empty() { crate::ai::default_model() } else { PathBuf::from(ai_model.trim()) };
    let ai_addr = if ai_server.trim().is_empty() { "127.0.0.1:8012".to_string() } else { ai_server.trim().trim_start_matches("http://").trim_end_matches('/').to_string() };
    std::thread::Builder::new()
        .name("tenet-commit-msg".into())
        .spawn(move || {
            let set = |f: &dyn Fn(&mut State)| {
                if let Ok(mut s) = sh.lock() {
                    f(&mut s);
                }
                ctx.request_repaint();
            };
            let result = run(&top, &files, instruct.as_deref(), &base_model, &ai_addr, &cn, &|phase: &str| set(&|s| s.phase = phase.to_string()), &|piece: &str| {
                set(&|s| s.text.push_str(piece));
            });
            set(&|s| {
                s.done = true;
                match &result {
                    Ok(()) => s.text = tidy(&s.text),
                    Err(e) => s.error = Some(e.clone()),
                }
            });
        })
        .ok();
    CommitGen { shared, cancel, started: Instant::now() }
}

#[allow(clippy::too_many_arguments)]
fn run(top: &Path, files: &[(String, PathBuf)], instruct: Option<&Path>, base_model: &Path, ai_addr: &str, cancel: &AtomicBool, phase: &dyn Fn(&str), piece: &dyn Fn(&str)) -> Result<(), String> {
    let recent: Vec<String> = git(top, &["log", "--format=%s", "-8"]).lines().map(|l| l.chars().take(160).collect()).collect();
    let cancelled = || cancel.load(Ordering::SeqCst);
    if let Some(model) = instruct {
        let (stat, patch) = changes(top, files, 14_000);
        if stat.trim().is_empty() && patch.trim().is_empty() {
            return Err(t("aucune modification dans les fichiers cochés").into());
        }
        phase(t("chargement du modèle…"));
        let (mut child, addr) = crate::ai::spawn_server(model, 16_384)?;
        let _guard = KillOnDrop(&mut child);
        if !wait_ready(addr, cancel, 90) {
            return Err(if cancelled() { t("annulé").into() } else { t("le modèle ne démarre pas (llama-server)").into() });
        }
        phase(t("rédaction…"));
        // Le style du dépôt, décrit plutôt que montré : avec des exemples sous les yeux, le
        // petit modèle en recopiait un, sans rapport avec les modifications.
        let style = style_of(&recent);
        let body = serde_json::json!({
            "messages": [
                {"role": "system", "content": format!("Tu écris le message de commit git qui résume les modifications fournies. Une seule ligne, moins de 90 caractères, {style}. Décris uniquement ce que montre le diff, sans inventer. Si plusieurs fichiers changent, résume le point commun. Réponds par le message seul.")},
                {"role": "user", "content": format!("Fichiers modifiés :\n{stat}\nDiff :\n{patch}\n\nMessage de commit :")},
            ],
            "temperature": 0.2,
            "max_tokens": 80,
            "stop": ["\n"],
            "stream": true,
            "cache_prompt": true,
        });
        let mut all = String::new();
        crate::ai::post_sse(addr, "/v1/chat/completions", &body, Duration::from_secs(120), &mut |v| {
            if let Some(c) = v.pointer("/choices/0/delta/content").and_then(|c| c.as_str()) {
                all.push_str(c);
                piece(c);
            }
            !cancelled()
        })
        .ok_or_else(|| t("le modèle n'a pas répondu").to_string())?;
        let msg = tidy(&all);
        if msg.is_empty() {
            return Err(t("le modèle n'a rien proposé").into());
        }
        if recent.iter().any(|r| copied(&msg, r)) {
            return Err(t("le modèle a recopié un ancien message ; écrivez-le vous-même").into());
        }
        return Ok(());
    }
    // Le modèle de l'autocomplétion : continuation d'un « git commit -m " » après le diff.
    let (stat, patch) = changes(top, files, 5_000);
    if stat.trim().is_empty() && patch.trim().is_empty() {
        return Err(t("aucune modification dans les fichiers cochés").into());
    }
    let mut own = None;
    let addr = match ai_addr.to_socket_addrs().ok().and_then(|mut a| a.next()).filter(|a| crate::ai::healthy(*a)) {
        Some(a) => a,
        None => {
            if !base_model.is_file() {
                return Err(format!("{} : {}", t("Modèle introuvable"), base_model.display()));
            }
            phase(t("chargement du modèle…"));
            let (child, addr) = crate::ai::spawn_server(base_model, 8192)?;
            own = Some(child);
            if !wait_ready(addr, cancel, 60) {
                if let Some(mut c) = own {
                    let _ = c.kill();
                }
                return Err(t("le modèle ne démarre pas (llama-server)").into());
            }
            addr
        }
    };
    phase(t("rédaction…"));
    let log: String = recent.iter().take(5).map(|m| format!("{}\n", m.chars().take(100).collect::<String>())).collect();
    let prompt = format!("$ git log --format=%s -5\n{log}$ git diff --stat\n{stat}$ git diff\n{patch}\n$ git commit -am \"");
    let body = serde_json::json!({"prompt": prompt, "n_predict": 80, "temperature": 0.1, "stop": ["\n", "\""], "stream": true, "cache_prompt": true});
    let mut all = String::new();
    let r = crate::ai::post_sse(addr, "/completion", &body, Duration::from_secs(60), &mut |v| {
        if let Some(c) = v.get("content").and_then(|c| c.as_str()) {
            all.push_str(c);
            piece(c);
        }
        !cancelled() && v.get("stop").and_then(|s| s.as_bool()) != Some(true)
    });
    if let Some(mut c) = own {
        let _ = c.kill();
        let _ = c.wait();
    }
    r.ok_or_else(|| t("le modèle n'a pas répondu").to_string())?;
    if recent.iter().any(|old| copied(&tidy(&all), old)) {
        return Err(t("le modèle a recopié un ancien message ; écrivez-le vous-même").into());
    }
    Ok(())
}

struct KillOnDrop<'a>(&'a mut std::process::Child);

impl Drop for KillOnDrop<'_> {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spots_copies_and_style() {
        assert!(copied("feat(deploy): commande diff : compare des fichiers", "feat(deploy): commande diff : compare des fichiers ou dossiers locaux"));
        assert!(!copied("fix(users): validation 2FA imposée", "feat(deploy): commande diff : compare des fichiers"));
        assert!(style_of(&["feat(x): ajoute le menu".into(), "fix: corrige la date".into()]).contains("type(portée)"));
        assert!(style_of(&["Add menu".into(), "Fix crash".into()]).starts_with("in English"));
        let mixed: Vec<String> = ["Fusion de feature/x", "Correctif sur master", "Peaufine X", "Ajoute la fonction X", "local only"].map(String::from).to_vec();
        assert!(style_of(&mixed).starts_with("en français"));
    }

    #[test]
    fn tidies_answers() {
        assert_eq!(tidy("```\nfix(sql): colonnes inconnues\n```"), "fix(sql): colonnes inconnues");
        assert_eq!(tidy("\"feat: terminal\""), "feat: terminal");
        assert_eq!(tidy("Commit message: feat: x"), "feat: x");
    }
}
