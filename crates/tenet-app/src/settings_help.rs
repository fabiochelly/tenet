//! Aide contextuelle de settings.json : pour chaque clé, sa description (tirée des commentaires
//! de `Settings`, une seule source), son type, sa valeur par défaut et ses valeurs possibles ;
//! et la vérification du fichier (clé inconnue, mauvais type, valeur hors liste).

use std::sync::OnceLock;

use serde_json::Value;

use crate::editor::{Diagnostic, Severity};
use crate::i18n::{t, tr};
use crate::settings::Settings;

#[derive(Clone, Debug)]
pub struct KeyDoc {
    pub key: String,
    pub doc: String,
    pub default: Value,
    /// Valeurs permises (texte entre « »), vide : libre.
    pub values: Vec<String>,
    /// Peut valoir null (Option).
    pub nullable: bool,
    /// Un nombre (Option<f32>…) : null par défaut, mais un nombre sinon.
    pub numeric: bool,
}

impl KeyDoc {
    pub fn type_name(&self) -> &'static str {
        match &self.default {
            Value::Bool(_) => t("booléen"),
            Value::Number(n) if n.is_f64() => t("nombre"),
            Value::Number(_) => t("entier"),
            Value::String(_) => t("texte"),
            Value::Array(_) => t("liste"),
            Value::Object(_) => t("objet"),
            Value::Null if self.numeric => t("nombre ou null"),
            Value::Null => t("texte ou null"),
        }
    }
}

/// Les clés, dans l'ordre de la structure.
pub fn keys() -> &'static [KeyDoc] {
    static KEYS: OnceLock<Vec<KeyDoc>> = OnceLock::new();
    KEYS.get_or_init(|| parse(include_str!("settings.rs")))
}

fn parse(src: &str) -> Vec<KeyDoc> {
    let defaults = serde_json::to_value(Settings::default()).unwrap_or(Value::Null);
    let start = src.find("pub struct Settings {").unwrap_or(0);
    let body = &src[start..];
    let body = &body[..body.find("\n}").unwrap_or(body.len())];
    let mut out = Vec::new();
    let mut doc: Vec<String> = Vec::new();
    let mut last_doc = String::new();
    let mut fresh = false;
    for line in body.lines().skip(1) {
        let l = line.trim();
        if let Some(d) = l.strip_prefix("///") {
            if !fresh {
                doc.clear();
                fresh = true;
            }
            doc.push(d.trim().to_string());
        } else if let Some(rest) = l.strip_prefix("pub ") {
            let Some((name, ty)) = rest.split_once(':') else { continue };
            if fresh {
                last_doc = doc.join(" ");
                fresh = false;
            }
            let values = quoted(&last_doc);
            let default = defaults.get(name.trim()).cloned().unwrap_or(Value::Null);
            // Les valeurs « » ne valent liste que pour un texte.
            let values = if default.is_string() { values } else { Vec::new() };
            let ty = ty.trim().trim_end_matches(',');
            let default = if ty == "f32" || ty == "Option<f32>" { shortest_f32(default) } else { default };
            let numeric = ["f32", "f64", "u8", "u16", "u32", "u64", "usize", "i32", "i64"].iter().any(|n| ty == format!("Option<{n}>"));
            out.push(KeyDoc { key: name.trim().to_string(), doc: last_doc.clone(), default, values, nullable: ty.starts_with("Option<"), numeric });
        }
    }
    out
}

/// Un f32 passé en f64 par serde s'écrit 1.5499999523162842 : on reprend l'écriture la plus
/// courte qui redonne le même f32 (1.55), pour l'affichage comme pour l'insertion.
fn shortest_f32(v: Value) -> Value {
    match v.as_f64() {
        Some(f) if v.is_f64() => (f as f32).to_string().parse::<f64>().ok().and_then(serde_json::Number::from_f64).map_or(v, Value::Number),
        _ => v,
    }
}

/// Les « valeurs » citées dans une description.
fn quoted(doc: &str) -> Vec<String> {
    let mut v = Vec::new();
    let mut rest = doc;
    while let Some(a) = rest.find('«') {
        let after = &rest[a + '«'.len_utf8()..];
        let Some(b) = after.find('»') else { break };
        let w = after[..b].trim();
        if !w.is_empty() && !w.contains(' ') && !v.iter().any(|x| x == w) {
            v.push(w.to_string());
        }
        rest = &after[b..];
    }
    v
}

/// Clés dont les valeurs citées ne sont que des propositions : toute autre valeur est permise.
const OPEN: &[&str] = &["gemini_model", "gemini_commit_model", "claude_commit_model", "claude_doc_model", "gemini_completion_model", "claude_completion_model"];

pub fn get(key: &str) -> Option<&'static KeyDoc> {
    keys().iter().find(|k| k.key == key)
}

/// La clé de premier niveau écrite sur cette ligne (`  "clé": …`).
pub fn key_on_line(line: &str) -> Option<String> {
    let l = line.trim_start();
    let indent = line.len() - l.len();
    let rest = l.strip_prefix('"')?;
    let end = rest.find('"')?;
    let after = rest[end + 1..].trim_start();
    (after.starts_with(':') && indent <= 4).then(|| rest[..end].to_string())
}

/// Où est la valeur sur la ligne de la clé : de après « : » jusqu'à la virgule finale.
/// + ou − sur la valeur d'une clé : un nombre avance d'un pas (1 pour un entier ; pour un
/// nombre à virgule, le pas qui convient à la clé), une valeur à choisir passe à la suivante ou à
/// la précédente (en boucle), un booléen s'inverse. None : rien à faire sur cette clé.
/// `fallback` sert à une clé numérique encore à null (la taille du code pour celle du terminal).
pub fn step_value(k: &KeyDoc, current: &str, up: bool, fallback: f64) -> Option<String> {
    let current = current.trim();
    if k.default.is_boolean() {
        return Some(if current == "true" { "false" } else { "true" }.to_string());
    }
    if !k.values.is_empty() {
        let now = current.trim_matches('"');
        let n = k.values.len();
        let i = k.values.iter().position(|v| v == now);
        let next = match (i, up) {
            (Some(i), true) => (i + 1) % n,
            (Some(i), false) => (i + n - 1) % n,
            (None, true) => 0,
            (None, false) => n - 1,
        };
        return Some(format!("\"{}\"", k.values[next]));
    }
    let float = k.numeric || k.default.as_f64().is_some_and(|_| !k.default.is_i64() && !k.default.is_u64());
    let int = k.default.is_i64() || k.default.is_u64();
    if !float && !int {
        return None;
    }
    let now = if current == "null" { fallback } else { current.parse::<f64>().ok()? };
    if float {
        let step = match k.key.as_str() {
            s if s.ends_with("font_size") => 0.5,
            "line_height" => 0.05,
            "wheel_lines" => 1.0,
            _ if now.abs() >= 10.0 => 1.0,
            _ => 0.1,
        };
        let v = ((now + if up { step } else { -step }) / step).round() * step;
        let v = v.max(0.0);
        let decimals = if step < 0.1 { 2 } else { 1 };
        Some(format!("{v:.decimals$}"))
    } else {
        let v = now as i64 + if up { 1 } else { -1 };
        Some(v.max(0).to_string())
    }
}

pub fn value_span(line: &str) -> Option<(usize, usize)> {
    let colon = line.find("\":")? + 2;
    let start = colon + (line[colon..].len() - line[colon..].trim_start().len());
    let trimmed = line.trim_end();
    let end = if trimmed.ends_with(',') { trimmed.len() - 1 } else { trimmed.len() };
    (end > start).then_some((line[..start].chars().count(), line[..end].chars().count()))
}

pub fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1; b.len() + 1];
        for (j, cb) in b.iter().enumerate() {
            cur[j + 1] = (prev[j] + (ca != *cb) as usize).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        prev = cur;
    }
    prev[b.len()]
}

/// Vérifie le fichier : JSON invalide, clés inconnues, types, valeurs hors liste.
pub fn validate(text: &str) -> Vec<Diagnostic> {
    let diag = |line: usize, col: usize, len: usize, severity: Severity, message: String| Diagnostic { line, col, end_line: line, end_col: col + len.max(1), severity, message, source: "settings.json", related: Vec::new() };
    let value: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => {
            let line = e.line().saturating_sub(1);
            let col = e.column().saturating_sub(1);
            return vec![diag(line, col, 1, Severity::Error, tr!("JSON invalide : {}", e))];
        }
    };
    let Value::Object(map) = value else {
        return vec![diag(0, 0, 1, Severity::Error, t("Le fichier doit être un objet { … }").into())];
    };
    let lines: Vec<&str> = text.lines().collect();
    let line_of = |key: &str| -> (usize, usize) {
        lines.iter().enumerate().find_map(|(i, l)| (key_on_line(l).as_deref() == Some(key)).then(|| (i, l.find('"').map_or(0, |b| l[..b].chars().count())))).unwrap_or((0, 0))
    };
    let mut out = Vec::new();
    for (key, v) in &map {
        let (line, col) = line_of(key);
        let len = key.chars().count() + 2;
        let Some(k) = get(key) else {
            let best = keys().iter().map(|k| (distance(key, &k.key), &k.key)).min();
            let msg = match best {
                Some((d, near)) if d <= 3 => tr!("Clé inconnue « {} » : vouliez-vous dire « {} » ?", key, near),
                _ => tr!("Clé inconnue « {} » : elle est ignorée", key),
            };
            out.push(diag(line, col, len, Severity::Warning, msg));
            continue;
        };
        let same_type = match (&k.default, v) {
            (_, Value::Null) => k.nullable,
            (Value::Null, Value::String(_)) => !k.numeric,
            (Value::Null, Value::Number(_)) => k.numeric,
            (Value::Bool(_), Value::Bool(_)) | (Value::String(_), Value::String(_)) | (Value::Array(_), Value::Array(_)) | (Value::Object(_), Value::Object(_)) => true,
            (Value::Number(d), Value::Number(n)) => d.is_f64() || n.is_u64() || n.is_i64(),
            _ => false,
        };
        if !same_type {
            out.push(diag(line, col, len, Severity::Error, tr!("« {} » attend un {} ; la valeur par défaut s'applique", key, k.type_name())));
        } else if let Value::String(s) = v
            && !k.values.is_empty()
            && !OPEN.contains(&key.as_str())
            && !k.values.iter().any(|x| x == s)
        {
            out.push(diag(line, col, len, Severity::Warning, tr!("« {} » n'est pas une valeur connue de « {} » ({})", s, key, k.values.join(", "))));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docs_from_the_struct() {
        let lang = get("language").unwrap();
        assert!(lang.doc.contains("Langue"));
        assert_eq!(lang.values, vec!["auto", "fr", "en", "es"]);
        // Une description vaut pour les champs qui la suivent sans la leur.
        assert_eq!(get("trackpad_inertia").unwrap().doc, get("trackpad_speed").unwrap().doc);
        assert!(get("code_font").unwrap().nullable);
        assert_eq!(get("method_border").unwrap().values, vec!["thin", "dotted", "none"]);
        assert_eq!(keys().len(), serde_json::to_value(Settings::default()).unwrap().as_object().unwrap().len());
    }

    #[test]
    fn float_defaults_are_written_short() {
        assert_eq!(serde_json::to_string(&get("line_height").unwrap().default).unwrap(), "1.55");
        assert_eq!(serde_json::to_string(&get("trackpad_speed").unwrap().default).unwrap(), "2.5");
        assert_eq!(serde_json::to_string(&get("wheel_lines").unwrap().default).unwrap(), "5.0");
        assert_eq!(get("line_height").unwrap().type_name(), get("wheel_lines").unwrap().type_name());
    }

    #[test]
    fn checks_the_file() {
        let d = validate("{\n  \"langage\": \"fr\",\n  \"wheel_lines\": \"3\",\n  \"method_border\": \"bold\",\n  \"code_font\": null\n}");
        assert_eq!(d.len(), 3, "{d:?}");
        assert!(d[0].message.contains("language") && d[0].line == 1);
        assert!(d.iter().any(|x| x.severity == Severity::Error && x.line == 2));
        assert!(d.iter().any(|x| x.message.contains("bold") && x.line == 3));
        assert_eq!(validate("{ \"a\": ").len(), 1);
        assert_eq!(value_span("  \"language\": \"fr\","), Some((14, 18)));
        let k = |name: &str| get(name).unwrap();
        assert_eq!(step_value(k("code_font_size"), "14.0", true, 0.0).as_deref(), Some("14.5"));
        assert_eq!(step_value(k("line_height"), "1.55", false, 0.0).as_deref(), Some("1.50"));
        assert_eq!(step_value(k("ai_delay_ms"), "150", true, 0.0).as_deref(), Some("151"));
        assert_eq!(step_value(k("ai_max_lines"), "0", false, 0.0).as_deref(), Some("0"));
        assert_eq!(step_value(k("terminal_font_size"), "null", true, 15.0).as_deref(), Some("15.5"));
        assert_eq!(step_value(k("smooth_scroll"), "true", true, 0.0).as_deref(), Some("false"));
        let theme = k("syntax_theme");
        let first = format!("\"{}\"", theme.values[0]);
        let last = format!("\"{}\"", theme.values[theme.values.len() - 1]);
        assert_eq!(step_value(theme, &last, true, 0.0), Some(first.clone()));
        assert_eq!(step_value(theme, &first, false, 0.0), Some(last));
        assert_eq!(step_value(k("gemini_key"), "\"abc\"", true, 0.0), None);
        assert_eq!(key_on_line("  \"language\": \"fr\","), Some("language".into()));
    }
}
#[cfg(test)]
mod numeric_option {
    #[test]
    fn a_number_is_accepted_for_a_numeric_option() {
        let k = super::get("terminal_font_size").unwrap();
        assert!(k.nullable && k.numeric);
        assert!(super::validate("{\n  \"terminal_font_size\": 13\n}").is_empty());
        assert!(!super::validate("{\n  \"terminal_font_size\": \"13\"\n}").is_empty());
        assert!(super::validate("{\n  \"ui_font\": \"Inter\"\n}").is_empty());
    }
}
