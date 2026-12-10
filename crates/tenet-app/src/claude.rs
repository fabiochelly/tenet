//! Claude (Anthropic) pour la génération de texte, par le programme `claude` (Claude Code) et
//! l'abonnement de l'utilisateur : pas de clé API. Chaque demande lance `claude -p`, sans
//! outils ni session enregistrée, depuis un dossier temporaire (aucun CLAUDE.md du projet).
//! Elle compte dans les limites d'utilisation de l'abonnement.

use std::io::{Read, Write};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::i18n::{t, tr};

/// Modèle par défaut pour chaque usage : Haiku (rapide) pour les textes courants, Sonnet pour
/// les messages de commit.
pub const DEFAULT_DOC_MODEL: &str = "haiku";
pub const DEFAULT_COMMIT_MODEL: &str = "sonnet";

/// Envoie la demande et passe la réponse à `on_piece` (en une fois, à la fin).
pub fn run(model: &str, system: &str, user: &str, cancel: &AtomicBool, on_piece: &mut dyn FnMut(&str)) -> Result<(), String> {
    let mut cmd = crate::platform::command("claude");
    cmd.args(["-p", "--model", model, "--output-format", "text", "--tools", "", "--no-session-persistence", "--strict-mcp-config", "--system-prompt", system])
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound { t("Claude : programme « claude » introuvable (Claude Code)").to_string() } else { format!("claude : {e}") }
    })?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(user.as_bytes());
    }
    let until = Instant::now() + Duration::from_secs(180);
    loop {
        if cancel.load(Ordering::SeqCst) || Instant::now() > until {
            let _ = child.kill();
            let _ = child.wait();
            return Err(if cancel.load(Ordering::SeqCst) { t("annulé").into() } else { t("Claude n'a pas répondu à temps").into() });
        }
        if child.try_wait().map_err(|e| e.to_string())?.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let (mut out, mut err) = (String::new(), String::new());
    if let Some(mut o) = child.stdout.take() {
        let _ = o.read_to_string(&mut out);
    }
    if let Some(mut e) = child.stderr.take() {
        let _ = e.read_to_string(&mut err);
    }
    let ok = child.wait().map(|s| s.success()).unwrap_or(false);
    if !ok || out.trim().is_empty() {
        let why = err.lines().chain(out.lines()).map(str::trim).find(|l| !l.is_empty()).unwrap_or("").to_string();
        return Err(tr!("Claude : {}", if why.is_empty() { t("aucune réponse").to_string() } else { why }));
    }
    on_piece(out.trim());
    Ok(())
}

#[cfg(test)]
mod tests {
    /// Avec l'abonnement : `cargo test -p tenet-app claude_live -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn claude_live() {
        let t0 = std::time::Instant::now();
        let mut all = String::new();
        let r = super::run("sonnet", "Tu écris un message de commit git d'une ligne, en français. Réponds par le message seul.", "Modifications :\n- git.rs (modifié) : ajouté push_error ; messages d'erreur clairs quand git push échoue\n", &std::sync::atomic::AtomicBool::new(false), &mut |p| all.push_str(p));
        println!("{r:?} en {:?}\n{all}", t0.elapsed());
    }
}
