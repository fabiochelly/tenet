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

/// Les deux usages : textes courants (PHPDoc, corriger, expliquer…) et messages de commit.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Use {
    Doc,
    Commit,
}

static CONFIG: Mutex<[Option<Config>; 2]> = Mutex::new([None, None]);

/// Modèle par défaut : rapide et peu coûteux, largement suffisant pour ces textes courts.
pub const DEFAULT_MODEL: &str = "gemini-3.1-flash-lite";
/// Pour les messages de commit, plus rares : un modèle qui comprend mieux l'intention.
pub const DEFAULT_COMMIT_MODEL: &str = "gemini-3.8-flash";

/// Un modèle proposé : identifiant, prix en dollars par million de jetons (entrée, sortie,
/// réflexion comprise, accès payant), accès gratuit, remarque.
pub struct Model {
    pub id: &'static str,
    pub input: f32,
    pub output: f32,
    pub free: bool,
    pub note: &'static str,
}

/// Tarifs relevés sur aistudio.google.com/docs/pricing le 10 décembre 2026.
pub const PRICES_DATE: &str = "10/12/2026";
pub const MODELS: &[Model] = &[
    Model { id: "gemini-3.1-flash-lite", input: 0.25, output: 1.50, free: true, note: "" },
    Model { id: "gemini-3.5-flash-lite", input: 0.30, output: 2.50, free: true, note: "" },
    Model { id: "gemini-2.5-flash-lite", input: 0.10, output: 0.40, free: true, note: "réservé aux comptes qui utilisaient déjà les modèles 2.5" },
    Model { id: "gemini-3-flash-preview", input: 0.50, output: 3.00, free: true, note: "préversion" },
    Model { id: "gemini-3.6-flash", input: 0.75, output: 3.75, free: true, note: "prix doublé au 1er janvier 2027" },
    Model { id: "gemini-3.8-flash", input: 0.75, output: 3.75, free: true, note: "prix doublé au 1er janvier 2027" },
    Model { id: "gemini-4-hydrogen", input: 1.50, output: 7.50, free: true, note: "" },
    Model { id: "gemini-4-neon", input: 3.00, output: 15.00, free: false, note: "" },
    Model { id: "gemini-4-carbon", input: 4.00, output: 20.00, free: false, note: "" },
    Model { id: "gemini-3.1-pro-preview", input: 2.00, output: 12.00, free: false, note: "préversion ; au-delà de 200 000 jetons : 4 $ / 18 $" },
];

/// Le tarif d'un modèle, en une ligne, pour l'aide des réglages.
pub fn price_info(id: &str) -> Option<String> {
    let m = MODELS.iter().find(|m| m.id == id)?;
    let money = |v: f32| format!("{v:.2} $").replace('.', if crate::i18n::lang() == crate::i18n::Lang::En { "." } else { "," });
    let mut s = tr!("{} : {} en entrée, {} en sortie par million de jetons", m.id, money(m.input), money(m.output));
    s.push_str(" · ");
    s.push_str(if m.free { t("accès gratuit possible (vos données peuvent alors servir à Google)") } else { t("payant uniquement") });
    if !m.note.is_empty() {
        s.push_str(" · ");
        s.push_str(t(m.note));
    }
    s.push_str(&tr!(" · tarifs du {}", PRICES_DATE));
    Some(s)
}

/// Applique les réglages : Gemini pour chaque usage où il est choisi (`doc_ai`, `commit_ai`).
pub fn configure(s: &crate::settings::Settings) {
    let key = if s.gemini_key.trim().is_empty() { std::env::var("GEMINI_API_KEY").unwrap_or_default() } else { s.gemini_key.trim().to_string() };
    let pick = |choice: &str, model: &str, default: &str| {
        choice.trim().eq_ignore_ascii_case("gemini").then(|| Config { key: key.clone(), model: if model.trim().is_empty() { default.to_string() } else { model.trim().to_string() } })
    };
    *CONFIG.lock().unwrap() = [pick(&s.doc_ai, &s.gemini_model, DEFAULT_MODEL), pick(&s.commit_ai, &s.gemini_commit_model, DEFAULT_COMMIT_MODEL)];
}

/// Gemini est choisi pour cet usage.
pub fn active(u: Use) -> Option<Config> {
    CONFIG.lock().unwrap()[u as usize].clone()
}

/// Le corps de la demande. Les modèles 2.5 « flash » réfléchissent par défaut, et cette
/// réflexion se prend sur le nombre de jetons de la réponse : coupée ici (textes courts).
fn body(model: &str, system: &str, user: &str, max_tokens: usize, thinking: bool) -> serde_json::Value {
    // La réflexion se prend sur les jetons de la réponse : de la place pour elle en plus.
    let mut generation = serde_json::json!({ "temperature": 0.2, "maxOutputTokens": max_tokens + 4096 });
    if thinking {
        if model.starts_with("gemini-2.5") {
            generation["thinkingConfig"] = serde_json::json!({ "thinkingBudget": 0 });
            generation["maxOutputTokens"] = serde_json::json!(max_tokens);
        } else {
            // Gemini 3 et 4 : réflexion au plus bas (textes courts, réponse rapide).
            generation["thinkingConfig"] = serde_json::json!({ "thinkingLevel": "low" });
        }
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
    let send = |thinking: bool| {
        client
            .post(&url)
            .header("x-goog-api-key", &cfg.key)
            .header("content-type", "application/json")
            .body(body(&cfg.model, system, user, max_tokens, thinking).to_string())
            .send()
            .map_err(|e| tr!("Gemini injoignable : {}", e))
    };
    let mut resp = send(true)?;
    // Un modèle qui refuse le réglage de réflexion : la demande repart sans.
    if resp.status().as_u16() == 400 {
        let text = resp.text().unwrap_or_default();
        if !text.to_lowercase().contains("think") {
            return Err(api_error(400, &text));
        }
        resp = send(false)?;
    }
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
        let b = body("gemini-2.5-flash-lite", "sys", "user", 300, true);
        assert_eq!(b["generationConfig"]["thinkingConfig"]["thinkingBudget"], 0);
        assert_eq!(b["systemInstruction"]["parts"][0]["text"], "sys");
        let b = body("gemini-3.1-flash-lite", "s", "u", 300, true);
        assert_eq!(b["generationConfig"]["thinkingConfig"]["thinkingLevel"], "low");
        assert_eq!(b["generationConfig"]["maxOutputTokens"], 4396);
        assert!(body("x", "s", "u", 1, false)["generationConfig"].get("thinkingConfig").is_none());
        assert!(price_info("gemini-3.1-flash-lite").unwrap().contains("0,25 $"));
        assert!(MODELS.iter().any(|m| m.id == DEFAULT_MODEL));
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
