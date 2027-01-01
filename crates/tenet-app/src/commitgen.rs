//! Le message de commit écrit par le modèle local, à partir des fichiers cochés : leur diff
//! (et le début des fichiers nouveaux), et les derniers messages du dépôt pour en reprendre le
//! style et la langue. Le texte arrive au fil de la génération dans la zone du message.
//!
//! Un modèle de rédaction (Marlin-4B, sinon un .gguf dont le nom contient « instruct », dans le
//! dossier des modèles, ou le réglage `local_model`) résume vraiment ; à défaut, le modèle de
//! l'autocomplétion continue un `git commit -m "` après le diff, plus sommaire.

use std::net::{SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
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
    crate::platform::command("git").arg("-C").arg(top).args(args).env("LC_ALL", "C").output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
}

/// Marlin-4B, conseillé pour les messages de commit et les petites corrections : mesuré meilleur
/// que Qwen2.5-Coder 1.5B Instruct. Son nom ne contient pas « instruct ».
const MARLIN: &str = "marlin-4b";
/// La première version de llama.cpp qui sait le lire.
const MARLIN_BUILD: u32 = 13_368;

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default()
}

pub fn is_marlin(p: &Path) -> bool {
    file_name(p).starts_with(MARLIN)
}

/// Les modèles de rédaction parmi `files`, Marlin-4B d'abord, puis les « instruct », du plus petit
/// au plus gros. Marlin est écarté si le `llama-server` installé (`build`) est trop ancien.
fn writing_models(files: Vec<(u64, PathBuf)>, build: impl Fn() -> Option<u32>) -> Vec<PathBuf> {
    let (mut marlin, mut instruct) = (Vec::new(), Vec::new());
    for (size, p) in files.into_iter().filter(|(_, p)| p.extension().is_some_and(|x| x == "gguf")) {
        if is_marlin(&p) {
            marlin.push((size, p));
        } else if file_name(&p).contains("instruct") {
            instruct.push((size, p));
        }
    }
    if !marlin.is_empty() && build().is_some_and(|b| b < MARLIN_BUILD) {
        crate::tools::want("llama", t("Marlin-4B demande un llama-server plus récent"));
        marlin.clear();
    }
    marlin.sort();
    instruct.sort();
    marlin.into_iter().chain(instruct).map(|(_, p)| p).collect()
}

/// Les modèles de rédaction du dossier des modèles, le préféré d'abord.
pub fn installed_models() -> Vec<PathBuf> {
    let files = std::fs::read_dir(crate::tools::models_dir()).into_iter().flatten().flatten().map(|e| e.path());
    writing_models(files.map(|p| (std::fs::metadata(&p).map_or(u64::MAX, |m| m.len()), p)).collect(), crate::tools::llama_build)
}

/// Le modèle de rédaction : le réglage, sinon le préféré (Marlin-4B, puis le plus rapide).
pub fn instruct_model(setting: &str) -> Option<PathBuf> {
    if !setting.trim().is_empty() {
        return Some(PathBuf::from(setting.trim())).filter(|p| p.is_file());
    }
    installed_models().into_iter().next()
}

/// Un fichier verrouillé, minifié ou généré : son contenu n'apprend rien au modèle.
fn generated(rel: &Path) -> bool {
    let name = rel.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let path = rel.to_string_lossy().replace('\\', "/");
    name.ends_with(".lock")
        || matches!(name.as_str(), "package-lock.json" | "pnpm-lock.yaml" | "yarn.lock" | "composer.lock" | "cargo.lock" | "poetry.lock")
        || name.ends_with(".min.js")
        || name.ends_with(".min.css")
        || name.ends_with(".map")
        || ["vendor/", "node_modules/", "dist/", "build/", "target/"].iter().any(|d| path.starts_with(d) || path.contains(&format!("/{d}")))
}

/// Les déclarations d'un fichier (classes, fonctions, méthodes, règles CSS), nommées avec leur
/// parent (« Classe::méthode »), avec leurs lignes (0 = première).
fn declarations(rel: &Path, text: &str) -> Vec<(String, usize, usize)> {
    let lang = tenet_core::Language::from_path(rel);
    let rope = tenet_core::Rope::from_str(text);
    let Some(syn) = tenet_core::syntax::Syntax::new(lang, &rope) else { return Vec::new() };
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut out = Vec::new();
    for it in tenet_core::outline::outline(&syn, &rope) {
        while stack.last().is_some_and(|(d, _)| *d >= it.depth) {
            stack.pop();
        }
        let name = match stack.last() {
            Some((_, parent)) => format!("{parent}::{}", it.name),
            None => it.name.clone(),
        };
        stack.push((it.depth, name.clone()));
        out.push((name, it.top_line.min(it.line), it.end_line.max(it.line)));
    }
    out
}

/// La déclaration la plus intérieure qui contient la ligne `line`.
fn innermost(decls: &[(String, usize, usize)], line: usize) -> Option<&str> {
    decls.iter().filter(|(_, a, b)| *a <= line && line <= *b).min_by_key(|(_, a, b)| b - a).map(|(n, _, _)| n.as_str())
}

/// Une ligne qui dit quelque chose : ni vide, ni accolade ou ponctuation seule.
fn telling(line: &str) -> bool {
    let t = line.trim();
    t.chars().filter(|c| c.is_alphanumeric()).count() >= 3
}

/// Ce que les modifications font, fichier par fichier, préparé par Tenet plutôt que le diff brut :
/// les fonctions et classes ajoutées, modifiées ou supprimées (trouvées par l'analyse
/// syntaxique de l'ancienne et de la nouvelle version), le nombre de lignes, et quelques lignes
/// changées significatives. Le petit modèle n'a plus qu'à formuler.
fn summary(top: &Path, files: &[(String, PathBuf)], max: usize) -> String {
    let has_head = !git(top, &["rev-parse", "--verify", "-q", "HEAD"]).trim().is_empty();
    let share = (max / files.len().max(1)).clamp(300, 1600);
    let mut out = String::new();
    for (code, rel) in files {
        let shown = rel.to_string_lossy().replace('\\', "/");
        if generated(rel) {
            out.push_str(&format!("- {shown} (fichier généré ou verrouillé, mis à jour)\n"));
            continue;
        }
        let new_file = code.contains('?') || code.trim_start().starts_with('A');
        let deleted = code.contains('D');
        let new_text = if deleted { String::new() } else { std::fs::read_to_string(top.join(rel)).unwrap_or_default() };
        let old_text = if new_file || !has_head { String::new() } else { git(top, &["show", &format!("HEAD:{shown}")]) };
        // Lignes changées : (côté ancien, côté nouveau) d'après `git diff -U0`.
        let (mut plus, mut minus): (Vec<(usize, String)>, Vec<(usize, String)>) = (Vec::new(), Vec::new());
        if new_file {
            plus = new_text.lines().enumerate().map(|(i, l)| (i, l.to_string())).collect();
        } else if deleted {
            minus = old_text.lines().enumerate().map(|(i, l)| (i, l.to_string())).collect();
        } else {
            let diff = git(top, &["diff", if has_head { "HEAD" } else { "--cached" }, "-U0", "--no-color", "--", &shown]);
            let (mut o, mut n) = (0usize, 0usize);
            for l in diff.lines() {
                if let Some(h) = l.strip_prefix("@@ -") {
                    let num = |s: &str| s.split(',').next().and_then(|x| x.parse::<usize>().ok()).unwrap_or(1);
                    let mut parts = h.split(' ');
                    o = num(parts.next().unwrap_or("1")).saturating_sub(1);
                    n = num(parts.next().unwrap_or("+1").trim_start_matches('+')).saturating_sub(1);
                } else if l.starts_with("+++") || l.starts_with("---") {
                } else if let Some(t) = l.strip_prefix('+') {
                    plus.push((n, t.to_string()));
                    n += 1;
                } else if let Some(t) = l.strip_prefix('-') {
                    minus.push((o, t.to_string()));
                    o += 1;
                }
            }
        }
        if plus.is_empty() && minus.is_empty() {
            continue;
        }
        let (new_decls, old_decls) = (declarations(rel, &new_text), declarations(rel, &old_text));
        let old_names: std::collections::HashSet<&str> = old_decls.iter().map(|d| d.0.as_str()).collect();
        let new_names: std::collections::HashSet<&str> = new_decls.iter().map(|d| d.0.as_str()).collect();
        let (mut added, mut changed, mut removed): (Vec<&str>, Vec<&str>, Vec<&str>) = (Vec::new(), Vec::new(), Vec::new());
        fn push<'a>(v: &mut Vec<&'a str>, n: &'a str) {
            if !v.contains(&n) {
                v.push(n);
            }
        }
        for (line, _) in &plus {
            if let Some(n) = innermost(&new_decls, *line) {
                if old_names.contains(n) { push(&mut changed, n) } else { push(&mut added, n) }
            }
        }
        for (line, _) in &minus {
            if let Some(n) = innermost(&old_decls, *line) {
                if !new_names.contains(n) {
                    push(&mut removed, n);
                } else if !added.contains(&n) {
                    push(&mut changed, n);
                }
            }
        }
        let state = if new_file { "nouveau" } else if deleted { "supprimé" } else { "modifié" };
        let mut block = format!("- {shown} ({state}, +{} −{})\n", plus.len(), minus.len());
        let list = |label: &str, v: &[&str]| if v.is_empty() { String::new() } else { format!("  {label} : {}\n", v.iter().take(12).copied().collect::<Vec<_>>().join(", ")) };
        block.push_str(&list("ajouté", &added));
        block.push_str(&list("modifié", &changed));
        block.push_str(&list("supprimé", &removed));
        // Quelques lignes qui parlent, les ajouts d'abord.
        let mut lines: Vec<String> = Vec::new();
        for (sign, set) in [('+', &plus), ('-', &minus)] {
            for (_, l) in set.iter().filter(|(_, l)| telling(l)) {
                if lines.len() >= 8 {
                    break;
                }
                let t: String = l.trim().chars().take(110).collect();
                lines.push(format!("  {sign} {t}\n"));
            }
        }
        for l in lines {
            if block.len() + l.len() > share {
                break;
            }
            block.push_str(&l);
        }
        if out.len() + block.len() > max {
            out.push_str("- … (autres fichiers)\n");
            break;
        }
        out.push_str(&block);
    }
    out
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

/// La consigne du message de commit (système, utilisateur), pour le modèle local comme pour Gemini.
fn commit_prompt(style: &str, facts: &str) -> (String, String) {
    (
        format!("Tu écris le message de commit git qui résume des modifications. On te donne, pour chaque fichier, les fonctions et classes ajoutées, modifiées ou supprimées, et quelques lignes changées (+ ajoutée, - retirée). Déduis-en l'intention du changement et écris-la. Une seule ligne, moins de 90 caractères, {style}. Ne cite pas de noms de fichiers sauf s'ils sont le sujet ; n'invente rien. Si plusieurs fichiers changent, résume le point commun. Réponds par le message seul, sans guillemets."),
        format!("Modifications :\n{facts}\nMessage de commit :"),
    )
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

pub fn start(ctx: &egui::Context, top: &Path, files: Vec<(String, PathBuf)>, commit_model: &str, ai_server: &str, ai_model: &str, warm: Option<SocketAddr>) -> CommitGen {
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
            let result = run(&top, &files, instruct.as_deref(), warm, &base_model, &ai_addr, &cn, &|phase: &str| set(&|s| s.phase = phase.to_string()), &|piece: &str| {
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
fn run(top: &Path, files: &[(String, PathBuf)], instruct: Option<&Path>, warm: Option<SocketAddr>, base_model: &Path, ai_addr: &str, cancel: &AtomicBool, phase: &dyn Fn(&str), piece: &dyn Fn(&str)) -> Result<(), String> {
    let recent: Vec<String> = git(top, &["log", "--format=%s", "-8"]).lines().map(|l| l.chars().take(160).collect()).collect();
    let cancelled = || cancel.load(Ordering::SeqCst);
    if let Some(remote) = crate::textai::active(crate::textai::Use::Commit) {
        let facts = summary(top, files, 12_000);
        if facts.trim().is_empty() {
            return Err(t("aucune modification dans les fichiers cochés").into());
        }
        phase(t(remote.phase()));
        let (system, user) = commit_prompt(&style_of(&recent), &facts);
        remote.run(&system, &user, 120, cancel, &mut |p| piece(p))?;
        return Ok(());
    }
    if let Some(model) = instruct {
        let facts = summary(top, files, 6_000);
        if facts.trim().is_empty() {
            return Err(t("aucune modification dans les fichiers cochés").into());
        }
        // Le modèle tourne déjà s'il a été lancé à l'ouverture du panneau ; sinon on le lance.
        let mut own = None;
        let addr = match warm {
            Some(a) => a,
            None => {
                let (child, a) = crate::ai::spawn_server(model, WARM_CTX)?;
                own = Some(child);
                a
            }
        };
        let _guard = own.as_mut().map(KillOnDrop);
        if !crate::ai::healthy(addr) {
            phase(t("chargement du modèle…"));
        }
        if !wait_ready(addr, cancel, 90) {
            return Err(if cancelled() { t("annulé").into() } else { t("le modèle ne démarre pas (llama-server)").into() });
        }
        phase(t("rédaction…"));
        // Le style du dépôt, décrit plutôt que montré : avec des exemples sous les yeux, le
        // petit modèle en recopiait un, sans rapport avec les modifications.
        let (system, user) = commit_prompt(&style_of(&recent), &facts);
        let body = serde_json::json!({
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": user},
            ],
            "temperature": 0.2,
            "max_tokens": 80,
            "stop": ["\n"],
            // Un modèle qui réfléchit (Marlin) userait les 80 jetons avant d'écrire.
            "chat_template_kwargs": {"enable_thinking": false},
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
    let facts = summary(top, files, 4_000);
    if facts.trim().is_empty() {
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
    let prompt = format!("$ git log --format=%s -5\n{log}$ tenet changes\n{facts}\n$ git commit -am \"");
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

/// Taille de contexte du modèle « instruct » : le résumé tient en quelques milliers de jetons.
const WARM_CTX: usize = 8192;

/// Le modèle « instruct » chargé d'avance, tant que le panneau des modifications est ouvert :
/// « Rédiger le message » n'attend plus son chargement. Arrêté quand on le lâche.
pub struct Warm {
    child: std::process::Child,
    pub addr: SocketAddr,
}

impl Warm {
    pub fn start(commit_model: &str) -> Option<Self> {
        let model = instruct_model(commit_model)?;
        let (child, addr) = crate::ai::spawn_server(&model, WARM_CTX).map_err(|e| eprintln!("modèle des commits : {e}")).ok()?;
        Some(Warm { child, addr })
    }
}

impl Drop for Warm {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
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

    /// `TENET_SUMMARY_REPO=… cargo test -p tenet-app show_summary -- --ignored --nocapture` :
    /// le résumé envoyé au modèle pour les fichiers modifiés de ce dépôt.
    #[test]
    #[ignore]
    fn show_summary() {
        let Ok(top) = std::env::var("TENET_SUMMARY_REPO") else { return };
        let top = PathBuf::from(top);
        let files: Vec<(String, PathBuf)> = git(&top, &["status", "--porcelain"]).lines().filter(|l| l.len() > 3).map(|l| (l[..2].to_string(), PathBuf::from(&l[3..]))).collect();
        println!("{}", summary(&top, &files, 6_000));
    }

    /// Le vrai message, avec le modèle installé, pour les fichiers modifiés de TENET_SUMMARY_REPO.
    #[test]
    #[ignore = "charge le modèle de rédaction"]
    fn live_commit() {
        let top = PathBuf::from(std::env::var("TENET_SUMMARY_REPO").expect("TENET_SUMMARY_REPO"));
        let files: Vec<(String, PathBuf)> = git(&top, &["status", "--porcelain"]).lines().filter(|l| l.len() > 3).map(|l| (l[..2].to_string(), PathBuf::from(&l[3..]))).collect();
        let model = instruct_model("").expect("aucun modèle");
        let (all, started) = (Mutex::new(String::new()), Instant::now());
        let r = run(&top, &files, Some(&model), None, Path::new(""), "", &AtomicBool::new(false), &|p| println!("{p}"), &|p| all.lock().unwrap().push_str(p));
        println!("{} ({:?}) en {:?} : {}", model.display(), r, started.elapsed(), tidy(&all.lock().unwrap()));
        assert!(r.is_ok());
    }

    #[test]
    fn marlin_comes_first_when_llama_can_read_it() {
        let files = || vec![(3, PathBuf::from("big-instruct.gguf")), (1, PathBuf::from("small-Instruct.gguf")), (2, PathBuf::from("Marlin-4B-Q4_K_M.gguf")), (1, PathBuf::from("qwen-fim.gguf")), (1, PathBuf::from("marlin-4b.txt"))];
        let names = |b| writing_models(files(), || b).iter().map(|p| p.display().to_string()).collect::<Vec<_>>();
        assert_eq!(names(Some(13_880)), ["Marlin-4B-Q4_K_M.gguf", "small-Instruct.gguf", "big-instruct.gguf"]);
        assert_eq!(names(None).len(), 3, "version inconnue : on essaie");
        assert_eq!(names(Some(12_359)), ["small-Instruct.gguf", "big-instruct.gguf"]);
    }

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
