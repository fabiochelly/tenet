//! Gemini (Google) pour la génération de texte : PHPDoc, message de commit, corriger, expliquer,
//! chercher des failles. Choisi par le réglage `text_ai` ; l'autocomplétion reste locale.
//!
//! La clé vient du réglage `gemini_key`, sinon de la variable d'environnement GEMINI_API_KEY.
//! Seul le code concerné par la demande part chez Google (la fonction, le résumé des
//! modifications), jamais le projet entier.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::i18n::{t, tr};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Config {
    pub key: String,
    pub model: String,
}

static CONFIG: Mutex<Option<Config>> = Mutex::new(None);

/// Modèle par défaut : rapide et peu coûteux, largement suffisant pour ces textes courts.
pub const DEFAULT_MODEL: &str = "gemini-2.5-flash";

/// Applique les réglages : Gemini si `text_ai` vaut « gemini ».
pub fn configure(s: &crate::settings::Settings) {
    let cfg = s.text_ai.trim().eq_ignore_ascii_case("gemini").then(|| {
        let key = if s.gemini_key.trim().is_empty() { std::env::var("GEMINI_API_KEY").unwrap_or_default() } else { s.gemini_key.trim().to_string() };
        let model = if s.gemini_model.trim().is_empty() { DEFAULT_MODEL.to_string() } else { s.gemini_model.trim().to_string() };
        Config { key, model }
    });
    *CONFIG.lock().unwrap() = cfg;
}

/// Gemini est choisi pour la génération de texte.
pub fn active() -> Option<Config> {
    CONFIG.lock().unwrap().clone()
}

/// Le corps de la demande. Les modèles 2.5 « flash » réfléchissent par défaut, et cette
/// réflexion se prend sur le nombre de jetons de la réponse : coupée ici (textes courts).
fn body(model: &str, system: &str, user: &str, max_tokens: usize) -> serde_json::Value {
    let mut generation = serde_json::json!({ "temperature": 0.2, "maxOutputTokens": max_tokens });
    if model.contains("2.5-flash") {
        generation["thinkingConfig"] = serde_json::json!({ "thinkingBudget": 0 });
    } else {
        // Les autres modèles réfléchissent toujours : de la place pour cela en plus.
        generation["maxOutputTokens"] = serde_json::json!(max_tokens + 4096);
    }
    serde_json::json!({
        "systemInstruction": { "parts": [{ "text": system }] },
        "contents": [{ "role": "user", "parts": [{ "text": user }] }],
        "generationConfig": generation,
    })
}

/// Le texte d'un morceau de réponse (toutes ses parties, sans les pensées).
fn piece_text(v: &serde_json::Value) -> String {
    v.pointer("/candidates/0/content/parts")
        .and_then(|p| p.as_array())
        .map(|parts| parts.iter().filter(|p| p.get("thought").and_then(|t| t.as_bool()) != Some(true)).filter_map(|p| p.get("text").and_then(|t| t.as_str())).collect())
        .unwrap_or_default()
}

/// Un message d'erreur clair à partir de la réponse de l'API.
fn api_error(status: u16, body: &str) -> String {
    let msg = serde_json::from_str::<serde_json::Value>(body).ok().and_then(|v| v.pointer("/error/message").and_then(|m| m.as_str()).map(str::to_string)).unwrap_or_default();
    match status {
        400 if msg.contains("API key") => t("Gemini : clé invalide (réglage gemini_key)").to_string(),
        401 | 403 => t("Gemini : clé refusée (réglage gemini_key)").to_string(),
        404 => tr!("Gemini : modèle inconnu (réglage gemini_model) : {}", msg),
        429 => t("Gemini : quota dépassé, réessayez plus tard").to_string(),
        _ => tr!("Gemini : erreur {} : {}", status, msg.lines().next().unwrap_or("")),
    }
}

/// Envoie la demande et passe le texte au fil de l'eau à `on_piece`.
pub fn stream(cfg: &Config, system: &str, user: &str, max_tokens: usize, cancel: &AtomicBool, on_piece: &mut dyn FnMut(&str)) -> Result<(), String> {
    if cfg.key.is_empty() {
        return Err(t("Gemini : aucune clé (réglage gemini_key ou variable GEMINI_API_KEY)").into());
    }
    let url = format!("https://generativelanguage.googleapis.com/v1beta/models/{}:streamGenerateContent?alt=sse", cfg.model);
    let client = reqwest::blocking::Client::builder().timeout(Duration::from_secs(120)).build().map_err(|e| e.to_string())?;
    let resp = client
        .post(&url)
        .header("x-goog-api-key", &cfg.key)
        .header("content-type", "application/json")
        .body(body(&cfg.model, system, user, max_tokens).to_string())
        .send()
        .map_err(|e| tr!("Gemini injoignable : {}", e))?;
    let status = resp.status().as_u16();
    if status != 200 {
        let text = resp.text().unwrap_or_default();
        return Err(api_error(status, &text));
    }
    use std::io::BufRead;
    let reader = std::io::BufReader::new(resp);
    let mut got = false;
    for line in reader.lines() {
        if cancel.load(Ordering::SeqCst) {
            return Err(t("annulé").into());
        }
        let line = line.map_err(|e| e.to_string())?;
        let Some(data) = line.strip_prefix("data:") else { continue };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(data.trim()) else { continue };
        let text = piece_text(&v);
        if !text.is_empty() {
            got = true;
            on_piece(&text);
        }
    }
    if got { Ok(()) } else { Err(t("Gemini n'a rien répondu").into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_and_response_shapes() {
        let b = body("gemini-2.5-flash", "sys", "user", 300);
        assert_eq!(b["generationConfig"]["thinkingConfig"]["thinkingBudget"], 0);
        assert_eq!(b["systemInstruction"]["parts"][0]["text"], "sys");
        let b = body("gemini-2.5-pro", "s", "u", 300);
        assert_eq!(b["generationConfig"]["maxOutputTokens"], 4396);
        let v: serde_json::Value = serde_json::from_str(r#"{"candidates":[{"content":{"parts":[{"text":"pensée","thought":true},{"text":"Ajoute "},{"text":"X"}]}}]}"#).unwrap();
        assert_eq!(piece_text(&v), "Ajoute X");
        assert!(api_error(429, "{}").contains("quota"));
    }

    /// Avec une vraie clé : `GEMINI_API_KEY=… cargo test -p tenet-app gemini_live -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn gemini_live() {
        let cfg = Config { key: std::env::var("GEMINI_API_KEY").unwrap_or_default(), model: DEFAULT_MODEL.into() };
        let mut all = String::new();
        let r = stream(&cfg, "Réponds en une phrase.", "Que fait `array_flip` en PHP ?", 200, &AtomicBool::new(false), &mut |p| all.push_str(p));
        println!("{r:?}\n{all}");
    }
}
