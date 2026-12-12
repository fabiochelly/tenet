//! Fichiers `.http` / `.rest` (le client HTTP d'IntelliJ) : découpage en requêtes, variables
//! (`@nom = valeur`, environnements `http-client.env.json` et `http-client.private.env.json`,
//! variables dynamiques `{{$uuid}}`…), et mise en forme du JSON des réponses.
//!
//! Le format, tel qu'IntelliJ le lit :
//!
//! ```text
//! @host = https://exemple.org
//!
//! ### Connexion                  ← séparateur, nom facultatif
//! # @name login                  ← autre façon de nommer
//! POST {{host}}/api HTTP/1.1     ← méthode (GET par défaut), URL, version facultative
//!     ?page=2                    ← suite de l'URL, indentée
//! Content-Type: application/json
//!
//! { "user": "{{user}}" }         ← corps ; `< ./fichier.json` l'inclut depuis un fichier
//!
//! > {% client.global.set("t", response.body.token); %}   ← script de réponse, ignoré
//! ```

use std::collections::HashMap;
use std::ops::Range;

/// Les méthodes reconnues en tête de ligne.
pub const METHODS: &[&str] = &["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS", "TRACE", "CONNECT"];

/// Un morceau du corps : du texte, ou un fichier à inclure (`< chemin`, `<@ chemin` pour y
/// remplacer aussi les variables).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BodyPart {
    Text(String),
    File { path: String, substitute: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// Nom : texte après `###`, ou `# @name`.
    pub name: Option<String>,
    pub method: String,
    /// L'URL telle qu'écrite (variables comprises), suites indentées recollées.
    pub url: String,
    pub version: Option<String>,
    pub headers: Vec<(String, String)>,
    pub body: Vec<BodyPart>,
    /// Ligne de la méthode (0 = première) : marque ▶ de la gouttière.
    pub line: usize,
    /// Lignes du bloc (du séparateur exclu au suivant exclu).
    pub lines: Range<usize>,
    /// Lignes du script de réponse `> {% … %}`, s'il y en a un.
    pub handler: Option<Range<usize>>,
    /// Options en commentaire : `# @no-redirect`, `# @timeout 5`…
    pub tags: Vec<(String, String)>,
}

impl Request {
    /// Le libellé de la requête : son nom, sinon « MÉTHODE url ».
    pub fn title(&self) -> String {
        self.name.clone().unwrap_or_else(|| format!("{} {}", self.method, self.url))
    }

    /// Une option `# @tag valeur` (valeur vide pour `# @no-redirect`).
    pub fn tag(&self, name: &str) -> Option<&str> {
        self.tags.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

/// Une variable de fichier : `@nom = valeur`, à partir de sa ligne.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileVar {
    pub name: String,
    pub value: String,
    pub line: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HttpFile {
    pub requests: Vec<Request>,
    pub vars: Vec<FileVar>,
}

impl HttpFile {
    /// La requête dont le bloc contient la ligne.
    pub fn request_at(&self, line: usize) -> Option<&Request> {
        self.requests.iter().find(|r| r.lines.contains(&line))
    }

    /// Les variables de fichier connues à la ligne (la dernière définition l'emporte).
    pub fn vars_at(&self, line: usize) -> HashMap<String, String> {
        let mut out = HashMap::new();
        for v in self.vars.iter().filter(|v| v.line < line) {
            out.insert(v.name.clone(), v.value.clone());
        }
        out
    }
}

fn is_comment(t: &str) -> bool {
    t.starts_with('#') || t.starts_with("//")
}

/// Le texte d'un commentaire, sans son préfixe.
fn comment_body(t: &str) -> &str {
    t.strip_prefix("//").or_else(|| t.strip_prefix('#')).unwrap_or(t).trim()
}

/// `@nom = valeur` (aussi `# @nom = valeur`, comme dans certains fichiers d'IntelliJ).
fn file_var(t: &str) -> Option<(String, String)> {
    let t = if is_comment(t) { comment_body(t) } else { t };
    let rest = t.strip_prefix('@')?;
    let (name, value) = rest.split_once('=')?;
    let name = name.trim();
    if name.is_empty() || !name.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-' || c == '.') {
        return None;
    }
    Some((name.to_string(), value.trim().to_string()))
}

/// Une ligne de séparation `###` et son nom éventuel.
pub fn separator(line: &str) -> Option<&str> {
    line.trim_start().strip_prefix("###").map(|n| n.trim())
}

/// Méthode, URL, version d'une ligne de requête ; None si la ligne n'en est pas une.
fn request_line(t: &str) -> Option<(String, String, Option<String>)> {
    let mut parts: Vec<&str> = t.split_whitespace().collect();
    if parts.is_empty() {
        return None;
    }
    let method = if METHODS.contains(&parts[0]) { parts.remove(0).to_string() } else { "GET".to_string() };
    if parts.is_empty() {
        return None;
    }
    let version = parts.last().filter(|p| p.starts_with("HTTP/")).map(|p| p.to_string());
    if version.is_some() {
        parts.pop();
    }
    let url = parts.join(" ");
    if url.is_empty() {
        return None;
    }
    // Sans méthode, la ligne doit ressembler à une URL.
    if !METHODS.contains(&t.split_whitespace().next().unwrap_or("")) && !(url.contains("://") || url.starts_with('/') || url.starts_with("{{") || url.starts_with("localhost")) {
        return None;
    }
    Some((method, url, version))
}

/// Découpe un fichier `.http`.
pub fn parse(text: &str) -> HttpFile {
    let lines: Vec<&str> = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
    let mut file = HttpFile::default();
    // Blocs : (nom du séparateur, lignes).
    let mut blocks: Vec<(Option<String>, Range<usize>)> = Vec::new();
    let mut start = 0;
    let mut name: Option<String> = None;
    for (i, l) in lines.iter().enumerate() {
        if let Some(n) = separator(l) {
            blocks.push((name.take(), start..i));
            start = i + 1;
            name = (!n.is_empty()).then(|| n.to_string());
        }
    }
    blocks.push((name, start..lines.len()));

    for (sep_name, range) in blocks {
        let mut name = sep_name;
        let mut tags = Vec::new();
        let mut i = range.start;
        // Avant la requête : vides, commentaires, variables.
        let mut req = None;
        while i < range.end {
            let t = lines[i].trim();
            if let Some((k, v)) = file_var(t) {
                file.vars.push(FileVar { name: k, value: v, line: i });
            } else if is_comment(t) {
                let c = comment_body(t);
                if let Some(tag) = c.strip_prefix('@') {
                    let (k, v) = tag.split_once(char::is_whitespace).map_or((tag, ""), |(k, v)| (k, v.trim()));
                    if k == "name" {
                        if !v.is_empty() {
                            name = Some(v.to_string());
                        }
                    } else {
                        tags.push((k.to_string(), v.to_string()));
                    }
                }
            } else if !t.is_empty() {
                req = request_line(t);
                if req.is_some() {
                    break;
                }
            }
            i += 1;
        }
        let Some((method, mut url, version)) = req else { continue };
        let line = i;
        i += 1;
        // Suites de l'URL : lignes indentées qui commencent par ? ou &, ou par / juste après.
        while i < range.end {
            let raw = lines[i];
            let t = raw.trim();
            if raw.starts_with(char::is_whitespace) && (t.starts_with('?') || t.starts_with('&') || t.starts_with('/')) {
                url.push_str(t);
                i += 1;
            } else {
                break;
            }
        }
        // En-têtes, jusqu'à la première ligne vide.
        let mut headers = Vec::new();
        while i < range.end {
            let t = lines[i].trim();
            if t.is_empty() {
                i += 1;
                break;
            }
            if t.starts_with('>') || t.starts_with("<>") || t.starts_with('<') {
                break;
            }
            if !is_comment(t)
                && let Some((k, v)) = t.split_once(':')
            {
                headers.push((k.trim().to_string(), v.trim().to_string()));
            }
            i += 1;
        }
        // Corps, jusqu'au script de réponse ou à la fin du bloc.
        let mut body_lines: Vec<(usize, &str)> = Vec::new();
        let mut handler = None;
        while i < range.end {
            let l = lines[i];
            let t = l.trim();
            if t.starts_with('>') && !t.starts_with(">>") {
                // `> {% … %}` (sur une ou plusieurs lignes) ou `> script.js`.
                let h_start = i;
                if t.contains("{%") && !t.contains("%}") {
                    while i + 1 < range.end && !lines[i].contains("%}") {
                        i += 1;
                    }
                }
                handler = Some(h_start..i + 1);
                i += 1;
                continue;
            }
            if t.starts_with("<>") || t.starts_with(">>") {
                i += 1;
                continue;
            }
            if handler.is_none() {
                body_lines.push((i, l));
            }
            i += 1;
        }
        // Fin du corps : lignes vides et commentaires qui précèdent le bloc suivant.
        while body_lines.last().is_some_and(|(_, l)| l.trim().is_empty() || is_comment(l.trim()) && !l.trim().starts_with("#{")) {
            body_lines.pop();
        }
        let mut body: Vec<BodyPart> = Vec::new();
        let mut text = String::new();
        for (_, l) in &body_lines {
            let t = l.trim_start();
            let file_ref = t.strip_prefix("<@").map(|p| (p, true)).or_else(|| t.strip_prefix("< ").map(|p| (p, false)));
            if let Some((p, substitute)) = file_ref {
                if !text.is_empty() {
                    body.push(BodyPart::Text(std::mem::take(&mut text)));
                }
                body.push(BodyPart::File { path: p.trim().to_string(), substitute });
            } else {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(l);
            }
        }
        if !text.is_empty() {
            body.push(BodyPart::Text(text));
        }
        file.requests.push(Request { name, method, url, version, headers, body, line, lines: range, handler, tags });
    }
    file
}

/// Remplace les `{{nom}}` ; renvoie les noms introuvables en erreur. Les espaces autour du
/// nom sont permis (`{{ host }}`).
pub fn substitute(s: &str, lookup: &dyn Fn(&str) -> Option<String>) -> Result<String, Vec<String>> {
    let mut out = String::with_capacity(s.len());
    let mut missing = Vec::new();
    let mut rest = s;
    while let Some(a) = rest.find("{{") {
        out.push_str(&rest[..a]);
        let after = &rest[a + 2..];
        let Some(b) = after.find("}}") else {
            out.push_str(&rest[a..]);
            rest = "";
            break;
        };
        let name = after[..b].trim();
        match lookup(name) {
            Some(v) => out.push_str(&v),
            None => {
                if !missing.iter().any(|m| m == name) {
                    missing.push(name.to_string());
                }
                out.push_str(&rest[a..a + 2 + b + 2]);
            }
        }
        rest = &after[b + 2..];
    }
    out.push_str(rest);
    if missing.is_empty() { Ok(out) } else { Err(missing) }
}

/// Remplacements de variables au plus, pour une substitution (au-delà : variable introuvable).
const MAX_EXPANSIONS: usize = 100_000;
/// Taille au plus de la valeur d'une variable une fois développée.
const MAX_EXPANDED: usize = 16 << 20;

/// Les variables d'un fichier, d'un environnement et les variables dynamiques, dans l'ordre
/// d'IntelliJ : fichier, puis environnement ; une variable de fichier peut citer les autres.
pub struct Vars {
    pub file: HashMap<String, String>,
    pub env: HashMap<String, String>,
}

impl Vars {
    pub fn lookup(&self, name: &str) -> Option<String> {
        self.lookup_depth(name, 0, &std::cell::Cell::new(MAX_EXPANSIONS))
    }

    /// `budget` : les remplacements qui restent pour toute la substitution. Sans lui, des
    /// variables qui citent chacune 50 fois la suivante sur 8 niveaux (`@v0 = {{v1}}{{v1}}…`)
    /// demanderaient 50⁸ remplacements et un texte exponentiel : l'envoi gelait.
    fn lookup_depth(&self, name: &str, depth: usize, budget: &std::cell::Cell<usize>) -> Option<String> {
        if budget.get() == 0 {
            return None;
        }
        budget.set(budget.get() - 1);
        if let Some(d) = dynamic(name) {
            return Some(d);
        }
        let raw = self.file.get(name).or_else(|| self.env.get(name))?;
        if depth > 8 {
            return None;
        }
        if !raw.contains("{{") {
            return Some(raw.clone());
        }
        substitute(raw, &|n| self.lookup_depth(n, depth + 1, budget)).ok().filter(|v| v.len() <= MAX_EXPANDED)
    }

    pub fn apply(&self, s: &str) -> Result<String, Vec<String>> {
        let budget = std::cell::Cell::new(MAX_EXPANSIONS);
        substitute(s, &|n| self.lookup_depth(n, 0, &budget))
    }
}

/// Un générateur pseudo-aléatoire suffisant pour des identifiants de test.
fn random_u64() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    h.finish()
}

pub fn uuid_v4() -> String {
    let (a, b) = (random_u64(), random_u64());
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&a.to_le_bytes());
    bytes[8..].copy_from_slice(&b.to_le_bytes());
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let h: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

/// Date UTC (secondes depuis 1970) en ISO 8601 : `2026-12-09T21:30:05Z`.
pub fn iso_utc(secs: u64) -> String {
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    // Jours → date civile (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem / 60 % 60, rem % 60)
}

/// Les variables dynamiques : `$uuid`, `$timestamp`, `$isoTimestamp`, `$randomInt`, et leurs
/// noms récents (`$random.uuid`, `$random.integer(min, max)`).
pub fn dynamic(name: &str) -> Option<String> {
    let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let name = name.strip_prefix('$')?;
    Some(match name {
        "uuid" | "random.uuid" => uuid_v4(),
        "timestamp" => now().as_secs().to_string(),
        "isoTimestamp" => iso_utc(now().as_secs()),
        "randomInt" => (random_u64() % 1001).to_string(),
        n if n.starts_with("random.integer") => {
            let args = n.trim_start_matches("random.integer").trim_start_matches('(').trim_end_matches(')');
            let nums: Vec<i64> = args.split(',').filter_map(|a| a.trim().parse().ok()).collect();
            let (lo, hi) = match nums[..] {
                [a, b] if b > a => (a, b),
                _ => (0, 1000),
            };
            // En arithmétique modulaire : `(i64::MIN, i64::MAX)` débordait (panique en débogage).
            let span = hi.wrapping_sub(lo) as u64;
            lo.wrapping_add((random_u64() % span) as i64).to_string()
        }
        _ => return None,
    })
}

/// Les noms des environnements de deux fichiers d'environnement (`$shared` exclu), triés.
pub fn env_names(public: Option<&str>, private: Option<&str>) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for text in [public, private].into_iter().flatten() {
        if let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(text) {
            for k in map.keys() {
                if !k.starts_with('$') && !names.contains(k) {
                    names.push(k.clone());
                }
            }
        }
    }
    names.sort();
    names
}

fn flatten(prefix: &str, v: &serde_json::Value, out: &mut HashMap<String, String>) {
    match v {
        serde_json::Value::Object(map) => {
            for (k, v) in map {
                let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                flatten(&key, v, out);
            }
        }
        serde_json::Value::String(s) => {
            out.insert(prefix.to_string(), s.clone());
        }
        serde_json::Value::Null => {}
        other => {
            out.insert(prefix.to_string(), other.to_string());
        }
    }
}

/// Les variables d'un environnement : `$shared` puis l'environnement, du fichier public puis
/// du privé (le privé l'emporte). Erreur : un fichier n'est pas du JSON valide.
pub fn env_vars(public: Option<&str>, private: Option<&str>, env: &str) -> Result<HashMap<String, String>, String> {
    let mut out = HashMap::new();
    for (label, text) in [("http-client.env.json", public), ("http-client.private.env.json", private)] {
        let Some(text) = text else { continue };
        let v: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("{label} : {e}"))?;
        for section in ["$shared", env] {
            if let Some(s) = v.get(section) {
                flatten("", s, &mut out);
            }
        }
    }
    Ok(out)
}

/// Remet en forme un JSON (indentation de 2), sans changer l'ordre des clés ni les nombres.
/// None si le texte n'a pas l'air d'être du JSON.
pub fn pretty_json(s: &str) -> Option<String> {
    let t = s.trim();
    if !(t.starts_with('{') || t.starts_with('[')) {
        return None;
    }
    let mut out = String::with_capacity(t.len() + t.len() / 4);
    let mut depth: usize = 0;
    let mut in_str = false;
    let mut escaped = false;
    let mut chars = t.chars().peekable();
    let newline = |out: &mut String, depth: usize| {
        out.push('\n');
        for _ in 0..depth {
            out.push_str("  ");
        }
    };
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => {
                in_str = true;
                out.push(c);
            }
            '{' | '[' => {
                out.push(c);
                // Vide : {} ou [] sur place.
                while chars.peek().is_some_and(|c| c.is_whitespace()) {
                    chars.next();
                }
                let close = if c == '{' { '}' } else { ']' };
                if chars.peek() == Some(&close) {
                    out.push(chars.next().unwrap());
                } else {
                    depth += 1;
                    newline(&mut out, depth);
                }
            }
            '}' | ']' => {
                depth = depth.checked_sub(1)?;
                newline(&mut out, depth);
                out.push(c);
            }
            ',' => {
                out.push(c);
                newline(&mut out, depth);
            }
            ':' => out.push_str(": "),
            c if c.is_whitespace() => {}
            c => out.push(c),
        }
    }
    (depth == 0 && !in_str).then_some(out)
}

/// Taille lisible : `512 o`, `4,2 Ko`… (unités françaises ; `units` donne les noms).
pub fn human_size(n: usize, units: [&str; 3]) -> String {
    if n < 1024 {
        format!("{n} {}", units[0])
    } else if n < 1024 * 1024 {
        format!("{:.1} {}", n as f64 / 1024.0, units[1])
    } else {
        format!("{:.1} {}", n as f64 / (1024.0 * 1024.0), units[2])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "@host = http://localhost:8080
@token = abc

### Connect
POST {{host}}/api HTTP/1.1
Content-Type: application/json
Authorization: Bearer {{token}}

{
    \"pilot\": \"connect\"
}


### Liste
# @name clients
GET {{host}}/clients
    ?page=2
    &size=10
Accept: application/json

> {%
    client.global.set(\"t\", response.body.token);
%}

###
https://example.org/plain

###
// seulement un commentaire
";

    #[test]
    fn splits_requests() {
        let f = parse(SAMPLE);
        assert_eq!(f.requests.len(), 3);
        let r = &f.requests[0];
        assert_eq!(r.name.as_deref(), Some("Connect"));
        assert_eq!(r.method, "POST");
        assert_eq!(r.url, "{{host}}/api");
        assert_eq!(r.version.as_deref(), Some("HTTP/1.1"));
        assert_eq!(r.headers, vec![("Content-Type".into(), "application/json".into()), ("Authorization".into(), "Bearer {{token}}".into())]);
        assert_eq!(r.body, vec![BodyPart::Text("{\n    \"pilot\": \"connect\"\n}".into())]);
        assert_eq!(r.line, 4);
        let r = &f.requests[1];
        assert_eq!(r.name.as_deref(), Some("clients"));
        assert_eq!(r.method, "GET");
        assert_eq!(r.url, "{{host}}/clients?page=2&size=10");
        assert_eq!(r.headers.len(), 1);
        assert!(r.body.is_empty());
        assert_eq!(r.handler, Some(20..23));
        let r = &f.requests[2];
        assert_eq!((r.method.as_str(), r.url.as_str(), r.name.as_deref()), ("GET", "https://example.org/plain", None));
        assert_eq!(f.vars.len(), 2);
    }

    #[test]
    fn request_under_the_caret() {
        let f = parse(SAMPLE);
        assert_eq!(f.request_at(0), None);
        assert_eq!(f.request_at(3), None, "le séparateur n'appartient à aucun bloc");
        assert_eq!(f.request_at(5).unwrap().name.as_deref(), Some("Connect"));
        assert_eq!(f.request_at(10).unwrap().name.as_deref(), Some("Connect"));
        assert_eq!(f.request_at(17).unwrap().name.as_deref(), Some("clients"));
        assert_eq!(f.request_at(28), None, "bloc sans requête");
    }

    #[test]
    fn single_request_without_separator_and_crlf() {
        let f = parse("GET http://a/b\r\nX-A: 1\r\n");
        assert_eq!(f.requests.len(), 1);
        assert_eq!(f.requests[0].url, "http://a/b");
        assert_eq!(f.requests[0].headers, vec![("X-A".into(), "1".into())]);
        assert_eq!(f.request_at(2).unwrap().url, "http://a/b");
    }

    #[test]
    fn intellij_log_files_and_file_bodies() {
        let text = "POST https://x/api\nContent-Type: application/json\n\n< ./body.json\n\n<> 2026-06-10T141608.200.html\n\n###\n\nPUT https://x/b\n\n<@ ./tpl.json\n";
        let f = parse(text);
        assert_eq!(f.requests.len(), 2);
        assert_eq!(f.requests[0].body, vec![BodyPart::File { path: "./body.json".into(), substitute: false }]);
        assert_eq!(f.requests[1].body, vec![BodyPart::File { path: "./tpl.json".into(), substitute: true }]);
        assert_eq!(f.requests[1].line, 9);
    }

    #[test]
    fn tags_and_plain_text_lines_are_not_requests() {
        let f = parse("### a\n# @no-redirect\n# @timeout 5\nsome words here\nGET /x\n");
        assert_eq!(f.requests.len(), 1);
        assert_eq!(f.requests[0].url, "/x");
        assert_eq!(f.requests[0].tag("no-redirect"), Some(""));
        assert_eq!(f.requests[0].tag("timeout"), Some("5"));
    }

    #[test]
    fn variables() {
        let f = parse(SAMPLE);
        let vars = Vars { file: f.vars_at(4), env: HashMap::from([("token".into(), "env".into()), ("user".into(), "bob".into())]) };
        assert_eq!(vars.apply("{{host}}/api?u={{ user }}&t={{token}}").unwrap(), "http://localhost:8080/api?u=bob&t=abc");
        assert_eq!(vars.apply("{{nope}} {{host}} {{nope}}"), Err(vec!["nope".to_string()]));
        assert_eq!(vars.apply("{{ unterminated").unwrap(), "{{ unterminated");
        // Une variable de fichier peut citer l'environnement.
        let vars = Vars { file: HashMap::from([("url".into(), "{{base}}/v1".into())]), env: HashMap::from([("base".into(), "http://h".into())]) };
        assert_eq!(vars.apply("{{url}}/x").unwrap(), "http://h/v1/x");
        // Définition circulaire : pas de boucle infinie.
        let vars = Vars { file: HashMap::from([("a".into(), "{{a}}".into())]), env: HashMap::new() };
        assert!(vars.apply("{{a}}").is_err());
    }

    #[test]
    fn variables_by_position() {
        let f = parse("@a = 1\nGET http://x/{{a}}\n\n###\n@a = 2\nGET http://y/{{a}}\n");
        assert_eq!(f.vars_at(f.requests[0].line).get("a").map(String::as_str), Some("1"));
        assert_eq!(f.vars_at(f.requests[1].line).get("a").map(String::as_str), Some("2"));
    }

    #[test]
    fn dynamic_variables() {
        let u = dynamic("$uuid").unwrap();
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
        assert_ne!(u, dynamic("$random.uuid").unwrap());
        assert!(dynamic("$timestamp").unwrap().parse::<u64>().unwrap() > 1_700_000_000);
        assert!(dynamic("$randomInt").unwrap().parse::<u32>().unwrap() <= 1000);
        let n: i64 = dynamic("$random.integer(5, 7)").unwrap().parse().unwrap();
        assert!((5..7).contains(&n));
        assert!(dynamic("$isoTimestamp").unwrap().ends_with('Z'));
        assert_eq!(dynamic("$nope"), None);
        assert_eq!(dynamic("uuid"), None);
        assert_eq!(iso_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso_utc(1_796_850_005), "2026-12-09T21:00:05Z");
        assert_eq!(iso_utc(951_782_400), "2000-02-29T00:00:00Z");
    }

    #[test]
    fn environments() {
        let public = r#"{"dev": {"host": "http://localhost", "port": 8080, "ssl": {"verify": false}}, "prod": {"host": "https://p"}, "$shared": {"v": "1"}}"#;
        let private = r#"{"dev": {"token": "secret"}, "local": {}}"#;
        assert_eq!(env_names(Some(public), Some(private)), vec!["dev", "local", "prod"]);
        let v = env_vars(Some(public), Some(private), "dev").unwrap();
        assert_eq!(v["host"], "http://localhost");
        assert_eq!(v["port"], "8080");
        assert_eq!(v["token"], "secret");
        assert_eq!(v["v"], "1");
        assert_eq!(v["ssl.verify"], "false");
        assert!(!env_vars(Some(public), None, "prod").unwrap().contains_key("token"));
        assert!(env_vars(Some("{oops"), None, "dev").is_err());
        assert!(env_names(None, None).is_empty());
    }

    #[test]
    fn json_formatting() {
        assert_eq!(pretty_json(r#"{"b":1,"a":[1, 2,{}],"s":"x,{y}: \"z\"","e":[]}"#).unwrap(), "{\n  \"b\": 1,\n  \"a\": [\n    1,\n    2,\n    {}\n  ],\n  \"s\": \"x,{y}: \\\"z\\\"\",\n  \"e\": []\n}");
        assert_eq!(pretty_json("<html>"), None);
        assert_eq!(pretty_json("{\"a\": 1"), None);
        assert_eq!(pretty_json("]"), None);
        assert_eq!(human_size(10, ["o", "Ko", "Mo"]), "10 o");
        assert_eq!(human_size(2048, ["o", "Ko", "Mo"]), "2.0 Ko");
    }

    #[test]
    fn author_style_file() {
        // Le format des fichiers d'IntelliJ : plusieurs requêtes nommées par ###, corps JSON.
        let text = "### Connect\nPOST https://h/api\nContent-Type: application/json\n\n{\n    \"pilot\": \"connect\"\n}\n\n\n### Send\nPOST https://h/api\nContent-Type: application/json\n\n{\n    \"dry_run\": true\n}\n";
        let f = parse(text);
        assert_eq!(f.requests.iter().map(|r| r.title()).collect::<Vec<_>>(), vec!["Connect", "Send"]);
        assert_eq!(f.requests[1].body, vec![BodyPart::Text("{\n    \"dry_run\": true\n}".into())]);
    }
}
