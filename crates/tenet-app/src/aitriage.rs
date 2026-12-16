//! « Vérifier avec l'IA » (Alt-Entrée sur un constat) : le modèle juge si l'alerte est un vrai
//! problème, avec la fonction qui la contient et les signatures qu'elle appelle. Jamais
//! automatique : seulement à la demande.
//!
//! Le modèle : celui des textes (`doc_model` : Gemini ou Claude) s'il est choisi ; sinon le
//! gros modèle de l'agent s'il est déjà chargé (il n'est jamais chargé pour ça) ; sinon le
//! modèle local de « Corriger avec l'IA ».
//!
//! Le verdict est gardé par (fichier, code, empreinte du texte de la fonction), sur disque :
//! la même question n'est jamais reposée tant que la fonction ne change pas.

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// L'entrée d'Alt-Entrée (sans modification du texte : traitée à part).
pub const ASK: &str = "Vérifier avec l'IA";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    /// Un vrai problème.
    Real,
    /// Une fausse alerte.
    False,
    Unsure,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Verdict {
    pub kind: Kind,
    pub reason: String,
    pub fix: Option<String>,
}

impl Verdict {
    /// La note ajoutée au constat (carte et infobulle).
    pub fn note(&self) -> String {
        let head = match self.kind {
            Kind::Real => crate::i18n::t("IA : vrai problème"),
            Kind::False => crate::i18n::t("IA : fausse alerte probable (Alt-Entrée pour l'ignorer)"),
            Kind::Unsure => crate::i18n::t("IA : incertain"),
        };
        let mut s = format!("{head} — {}", self.reason.trim());
        if let Some(f) = self.fix.as_deref().map(str::trim).filter(|f| !f.is_empty()) {
            s.push_str(&format!(" ; {} {f}", crate::i18n::t("correction :")));
        }
        s
    }
}

/// Empreinte FNV-1a du texte de la fonction, espaces de fin de ligne ignorés : un
/// enregistrement qui ne touche que la mise en forme de fin de ligne ne fait pas redemander.
pub fn fingerprint(text: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for line in text.lines() {
        for b in line.trim_end().bytes().chain(std::iter::once(b'\n')) {
            h = (h ^ b as u64).wrapping_mul(0x100000001b3);
        }
    }
    h
}

/// La clé d'un verdict.
pub fn key(rel: &str, code: &str, hash: u64) -> String {
    format!("{rel}\u{1}{code}\u{1}{hash:016x}")
}

/// La consigne et la demande. `region` : les lignes de la fonction, numérotées depuis
/// `start` (0) ; `line` : celle du constat ; `sigs` : les signatures utiles, une par ligne.
pub fn prompt(path: &str, lang: &str, problem: &str, line: usize, start: usize, region: &str, sigs: &[String]) -> (String, String) {
    let system = format!(
        "Tu es un relecteur de code expérimenté. Un analyseur statique a signalé un problème. \
Ta seule tâche : dire s'il s'agit d'un VRAI problème dans ce code précis, ou d'une FAUSSE alerte \
(le cas signalé ne peut pas se produire, il est déjà vérifié ailleurs dans la fonction, ou il est voulu). \
Juge seulement avec le code montré ; si l'information manque, réponds « incertain ». \
Réponds uniquement par un objet JSON sur une ligne, sans texte autour : \
{{\"verdict\": \"vrai\" | \"faux\" | \"incertain\", \"raison\": \"une phrase courte\", \"correction\": \"la ligne corrigée, ou vide\"}}. \
Pour la raison : {}",
        crate::aiask::answer_language()
    );
    let mut numbered = String::new();
    for (k, l) in region.lines().enumerate() {
        let n = start + k + 1;
        let mark = if start + k == line { ">>" } else { "  " };
        numbered.push_str(&format!("{mark}{n:>5} | {l}\n"));
    }
    let mut user = format!("Fichier : {path} ({lang})\nConstat ligne {} : {problem}\n\nCode (la ligne visée est marquée >>) :\n```\n{numbered}```\n", line + 1);
    if !sigs.is_empty() {
        user.push_str("\nSignatures des fonctions appelées :\n");
        for s in sigs.iter().take(12) {
            user.push_str(&format!("- {s}\n"));
        }
    }
    (system, user)
}

/// Le verdict dans la réponse : le premier objet JSON (dans un bloc ``` ou non), clés en
/// français ou en anglais ; à défaut, le mot du verdict en tête de réponse.
pub fn parse_reply(text: &str) -> Option<Verdict> {
    let kind_of = |s: &str| -> Option<Kind> {
        let s = s.trim().to_lowercase();
        Some(match s.as_str() {
            "vrai" | "true" | "real" | "yes" | "oui" | "bug" | "vrai problème" => Kind::Real,
            "faux" | "false" | "no" | "non" | "faux positif" | "false positive" | "fausse alerte" => Kind::False,
            "incertain" | "unsure" | "uncertain" | "unknown" | "inconnu" => Kind::Unsure,
            _ => return None,
        })
    };
    // Les blocs de réflexion (modèles qui pensent tout haut) ne comptent pas.
    let text = match text.rfind("</think>") {
        Some(i) => &text[i + 8..],
        None => text,
    };
    let mut from = 0;
    while let Some(open) = text[from..].find('{').map(|i| from + i) {
        // L'accolade fermante correspondante, hors chaînes.
        let (mut depth, mut in_str, mut esc, mut close) = (0i32, false, false, None);
        for (i, c) in text[open..].char_indices() {
            if in_str {
                match (esc, c) {
                    (true, _) => esc = false,
                    (false, '\\') => esc = true,
                    (false, '"') => in_str = false,
                    _ => {}
                }
                continue;
            }
            match c {
                '"' => in_str = true,
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(open + i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(close) = close else { break };
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text[open..=close]) {
            let get = |keys: &[&str]| keys.iter().find_map(|k| v.get(*k)).map(|x| match x {
                serde_json::Value::String(s) => s.clone(),
                serde_json::Value::Bool(b) => b.to_string(),
                serde_json::Value::Null => String::new(),
                o => o.to_string(),
            });
            if let Some(kind) = get(&["verdict", "is_bug", "bug", "real"]).and_then(|s| kind_of(&s)) {
                let reason = get(&["raison", "reason", "explication", "explanation"]).unwrap_or_default();
                let fix = get(&["correction", "fix", "suggestion"]).filter(|f| !f.trim().is_empty());
                return Some(Verdict { kind, reason, fix });
            }
        }
        from = close + 1;
    }
    let first = text.trim().split(|c: char| !c.is_alphabetic()).find(|w| !w.is_empty())?;
    let kind = kind_of(first)?;
    Some(Verdict { kind, reason: text.trim()[first.len()..].trim_start_matches([' ', ':', '-', '—', '.']).lines().next().unwrap_or("").to_string(), fix: None })
}

/// Les verdicts déjà rendus, gardés sur disque (`<état>/tenet/ai-triage.json`).
#[derive(Default)]
pub struct Store {
    map: HashMap<String, Verdict>,
    loaded: bool,
}

fn store_file() -> Option<PathBuf> {
    crate::platform::state_dir().map(|d| d.join("tenet").join("ai-triage.json"))
}

impl Store {
    fn load(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        if let Some(text) = store_file().and_then(|f| std::fs::read_to_string(f).ok()) {
            self.map = serde_json::from_str(&text).unwrap_or_default();
        }
    }

    pub fn get(&mut self, key: &str) -> Option<Verdict> {
        self.load();
        self.map.get(key).cloned()
    }

    pub fn put(&mut self, key: String, v: Verdict) {
        self.load();
        self.map.insert(key, v);
        // Plafond : les plus anciennes clés ne sont pas datées ; au-delà, on repart de zéro
        // plutôt que de grossir sans fin.
        if self.map.len() > 5000 {
            self.map.clear();
        }
        if let Some(f) = store_file() {
            let _ = std::fs::create_dir_all(f.parent().unwrap_or(std::path::Path::new(".")));
            let _ = std::fs::write(f, serde_json::to_string(&self.map).unwrap_or_default());
        }
    }
}

/// Les noms appelés dans un texte (`nom(`), sans les mots-clés, pour chercher leurs signatures.
pub fn called_names(text: &str) -> Vec<String> {
    const SKIP: &[&str] = &["if", "for", "foreach", "while", "switch", "match", "function", "fn", "return", "array", "list", "isset", "empty", "echo", "print", "catch", "elseif", "new", "and", "or", "not", "def", "print", "unset", "exit", "die"];
    let b = text.as_bytes();
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if !ident(b[i]) || b[i].is_ascii_digit() || (i > 0 && (ident(b[i - 1]) || b[i - 1] == b'$')) {
            i += 1;
            continue;
        }
        let s = i;
        while i < b.len() && ident(b[i]) {
            i += 1;
        }
        let mut n = i;
        while n < b.len() && b[n] == b' ' {
            n += 1;
        }
        let w = &text[s..i];
        if n < b.len() && b[n] == b'(' && w.len() > 1 && !SKIP.contains(&w.to_ascii_lowercase().as_str()) && !out.iter().any(|o| o == w) {
            out.push(w.to_string());
        }
    }
    out
}

/// Une demande en cours : la réponse du modèle, puis le verdict.
pub struct Pending {
    pub job: crate::aiask::Job,
    pub path: PathBuf,
    pub line: usize,
    pub code: String,
    pub key: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_are_read() {
        let v = parse_reply("{\"verdict\": \"faux\", \"raison\": \"$row est vérifié ligne 12\", \"correction\": \"\"}").unwrap();
        assert_eq!(v.kind, Kind::False);
        assert!(v.reason.contains("ligne 12"));
        assert_eq!(v.fix, None);
        let v = parse_reply("Voici :\n```json\n{\"verdict\":\"vrai\",\"raison\":\"null possible\",\"correction\":\"if ($u === null) return '';\"}\n```").unwrap();
        assert_eq!(v.kind, Kind::Real);
        assert_eq!(v.fix.as_deref(), Some("if ($u === null) return '';"));
        let v = parse_reply("<think>hmm {\"verdict\":\"vrai\"}</think>{\"verdict\":\"incertain\",\"reason\":\"le type de $x est inconnu\"}").unwrap();
        assert_eq!(v.kind, Kind::Unsure);
        let v = parse_reply("{\"note\": \"{pas ça}\"} {\"verdict\": \"false\", \"reason\": \"guarded\"}").unwrap();
        assert_eq!(v.kind, Kind::False);
        assert_eq!(parse_reply("Faux : la variable est toujours définie.").map(|v| v.kind), Some(Kind::False));
        assert_eq!(parse_reply("je ne sais pas"), None);
    }

    #[test]
    fn fingerprints_ignore_trailing_spaces_only() {
        assert_eq!(fingerprint("a  \nb"), fingerprint("a\nb"));
        assert_ne!(fingerprint("a\nb"), fingerprint("a\nc"));
        assert_ne!(key("x.php", "xss", 1), key("x.php", "sql-injection", 1));
    }

    #[test]
    fn prompt_marks_the_line() {
        let (_, user) = prompt("a.php", "PHP", "Faille XSS [xss]", 11, 10, "function f() {\n  echo $_GET['x'];\n}", &["esc(string $s): string".into()]);
        assert!(user.contains(">>   12 |   echo $_GET['x'];"));
        assert!(user.contains("- esc(string $s): string"));
        assert_eq!(called_names("if (xy($a) && f(1)) { $this->load( 1); array(1); }"), vec!["xy", "load"]);
    }
}
