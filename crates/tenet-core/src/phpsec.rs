//! Inspections PHP de sécurité qui se lisent dans le texte, sans suivre les données :
//!
//! - `loose-hash-compare` : `==` ou `!=` entre deux valeurs dont l'une est un hash, un jeton
//!   ou une signature ; PHP compare `"0e123…"` et `"0e456…"` comme des nombres (tous deux 0) :
//!   `hash_equals()` ;
//! - `weak-random` : `rand()`, `mt_rand()`, `uniqid()`… pour fabriquer un jeton, un mot de
//!   passe, un sel : prévisibles, `random_bytes()` / `random_int()` ;
//! - `weak-password-hash` : `md5()` / `sha1()` d'un mot de passe, au lieu de
//!   `password_hash()` ;
//! - `insecure-cookie` : `setcookie()` d'un cookie de session ou de connexion sans `httponly`
//!   (lisible par le JavaScript d'une page piégée) ;
//! - `unchecked-upload` : `move_uploaded_file()` qui garde le nom choisi par l'utilisateur
//!   sans que la fonction contrôle l'extension ni le type ;
//! - `hardcoded-secret` : mot de passe, clé d'API ou jeton écrit en dur dans le code ;
//! - `xxe` : XML lu avec `LIBXML_NOENT` (entités externes résolues).
//!
//! Les failles qui suivent une donnée de la requête HTTP (désérialisation, inclusion,
//! redirection, SSRF…) sont dans `phpflow`. Même principe que le reste : dans le doute, ne rien
//! dire ; les noms (variables, clés, fonctions) disent ce qu'est une valeur.

use std::sync::LazyLock;

use regex::Regex;
use tree_sitter::Node;

use crate::flat::{field, kind};

use crate::phpcheck::{Finding, Level};

fn text<'a>(n: Node, src: &'a [u8]) -> &'a str {
    std::str::from_utf8(&src[n.byte_range()]).unwrap_or("")
}

/// Le nom d'une fonction appelée, en minuscules, s'il est simple.
fn called(call: Node, src: &[u8]) -> Option<String> {
    if kind(call) != "function_call_expression" {
        return None;
    }
    let f = field(call, "function")?;
    if !matches!(kind(f), "name" | "qualified_name") {
        return None;
    }
    let name = text(f, src).trim_start_matches('\\');
    (!name.contains('\\')).then(|| name.to_ascii_lowercase())
}

/// Les expressions passées à un appel, dans l'ordre (sans les arguments nommés ni dépliés).
fn args<'t>(call: Node<'t>) -> Vec<Node<'t>> {
    let Some(a) = field(call, "arguments") else { return Vec::new() };
    let mut c = a.walk();
    a.named_children(&mut c).filter(|x| kind(x) == "argument").filter_map(|x| x.named_child(0)).collect()
}

/// Les mots d'un texte de code : identifiants coupés aux `_`, aux majuscules (camelCase) et à
/// tout ce qui n'est pas une lettre ou un chiffre, en minuscules ; plus chaque paire de mots
/// voisins collés (« api » + « key » → « apikey »). La définition de [`has_word`], qui les lit
/// sans les fabriquer.
#[cfg(test)]
fn words(s: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            if c.is_ascii_uppercase() && prev_lower && !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
            cur.push(c.to_ascii_lowercase());
        } else {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    let pairs: Vec<String> = out.windows(2).map(|w| format!("{}{}", w[0], w[1])).collect();
    out.extend(pairs);
    out
}

/// Un des mots de `s` ([`words`] : chaque mot, et chaque paire de mots voisins collés) est-il
/// dans `list` (en minuscules) ? Les mots sont lus en place, comparés sans la casse, au lieu
/// d'être recopiés un à un dans une liste : ce test est fait pour chaque élément de tableau,
/// affectation, propriété ou constante, et les fichiers de données (tableaux de milliers de
/// clés) le payaient d'autant d'allocations.
fn has_word(s: &str, list: &[&str]) -> bool {
    let b = s.as_bytes();
    let alone = |w: &[u8]| list.iter().any(|x| x.as_bytes().eq_ignore_ascii_case(w));
    let joined = |a: &[u8], w: &[u8]| {
        list.iter().any(|x| {
            let x = x.as_bytes();
            x.len() == a.len() + w.len() && x[..a.len()].eq_ignore_ascii_case(a) && x[a.len()..].eq_ignore_ascii_case(w)
        })
    };
    // Le mot qui précède (ses bornes), pour la paire qu'il forme avec le suivant.
    let mut prev: Option<(usize, usize)> = None;
    let mut found = |from: usize, to: usize| {
        let w = &b[from..to];
        let hit = alone(w) || prev.is_some_and(|(f, t)| joined(&b[f..t], w));
        prev = Some((from, to));
        hit
    };
    // Les coupures de `words`, octet par octet : un caractère non ASCII n'est fait que d'octets
    // qui ne sont ni lettres ni chiffres, et coupe comme lui.
    let mut start: Option<usize> = None;
    let mut prev_lower = false;
    for (i, &c) in b.iter().enumerate() {
        if c.is_ascii_alphanumeric() {
            match start {
                Some(from) if c.is_ascii_uppercase() && prev_lower => {
                    if found(from, i) {
                        return true;
                    }
                    start = Some(i);
                }
                Some(_) => {}
                None => start = Some(i),
            }
            prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        } else {
            if let Some(from) = start.take()
                && found(from, i)
            {
                return true;
            }
            prev_lower = false;
        }
    }
    start.is_some_and(|from| found(from, b.len()))
}

/// Ce qui dit qu'une valeur est un hash, un jeton ou une signature (comparaison).
const HASH_WORDS: &[&str] = &["hash", "token", "signature", "hmac", "csrf", "nonce", "digest", "md5", "sha1", "sha256", "sha512", "apikey", "secret"];
/// Ce qui dit qu'un nom désigne une sorte (de jeton, de hash), pas sa valeur.
const KIND_WORDS: &[&str] = &["type", "kind", "types", "kinds"];
/// Ce qui dit qu'une valeur doit être imprévisible (hasard).
const RANDOM_WORDS: &[&str] = &["token", "password", "passwd", "pwd", "secret", "salt", "nonce", "otp", "csrf", "apikey", "mdp", "motdepasse"];
/// Un mot de passe.
const PASSWORD_WORDS: &[&str] = &["password", "passwd", "pwd", "pass", "mdp", "motdepasse", "passe"];
/// Un secret écrit en dur : le nom de la variable, de la constante ou de la clé.
const SECRET_NAMES: &[&str] = &["password", "passwd", "pwd", "secret", "apikey", "privatekey", "clientsecret", "accesskey", "secretkey", "authtoken", "accesstoken", "apitoken", "mdp", "motdepasse"];
/// Un cookie de session ou de connexion.
const AUTH_COOKIE: &[&str] = &["token", "session", "sess", "sid", "auth", "remember", "login", "jwt", "csrf", "phpsessid", "rememberme"];

pub fn check(root: Node, src: &[u8], out: &mut Vec<Finding>) {
    check_flat(&crate::flat::Flat::new(root), src, out);
}

/// [`check`] sur les nœuds déjà relevés du fichier.
pub fn check_flat(flat: &crate::flat::Flat, src: &[u8], out: &mut Vec<Finding>) {
    flat.walk(0, |i, n, k| {
        match k {
            "binary_expression" => loose_hash(n, src, out),
            "function_call_expression" => match called(n, src).as_deref() {
                // `str_shuffle()` d'une liste de caractères écrite en clair : le mot de passe
                // entier en sort ; d'une valeur déjà tirée au hasard, il n'en change que l'ordre.
                Some("str_shuffle") if !args(n).first().is_some_and(|a| is_literal(*a, src)) => {}
                Some("rand" | "mt_rand" | "uniqid" | "lcg_value" | "str_shuffle" | "microtime") => weak_random(n, src, out),
                Some("md5" | "sha1") => weak_password(n, src, None, out),
                Some("hash") => {
                    let a = args(n);
                    if let Some(algo) = a.first().map(|x| text(*x, src).trim_matches(['\'', '"']).to_ascii_lowercase())
                        && matches!(algo.as_str(), "md5" | "sha1" | "sha256" | "sha512" | "crc32b")
                    {
                        // Un mot de passe mêlé à d'autres valeurs (sel, clé, nom) : une signature ou
                        // une clé dérivée (PDF, API), pas un mot de passe rangé.
                        if a.get(1).is_some_and(|x| matches!(kind(x), "variable_name" | "subscript_expression" | "member_access_expression")) {
                            weak_password(n, src, a.get(1).copied(), out);
                        }
                    }
                }
                Some("setcookie" | "setrawcookie") => insecure_cookie(n, src, out),
                Some("move_uploaded_file") => unchecked_upload(n, src, out),
                Some("define") => {
                    let a = args(n);
                    if let (Some(name), Some(value)) = (a.first(), a.get(1)) {
                        secret(text(*name, src), *value, src, out);
                    }
                }
                _ => {}
            },
            "name" if text(n, src) == "LIBXML_NOENT" => {
                out.push(Finding { range: n.byte_range(), level: Level::Warning, code: "xxe", args: vec!["LIBXML_NOENT".into()], notes: Vec::new() });
            }
            "const_element" => {
                if let (Some(name), Some(value)) = (n.named_child(0), n.named_child(1)) {
                    secret(text(name, src), value, src, out);
                }
            }
            "property_element" => {
                if let (Some(name), Some(value)) = (field(n, "name"), field(n, "default_value")) {
                    secret(text(name, src), value, src, out);
                }
            }
            "assignment_expression" => {
                if let (Some(l), Some(r)) = (field(n, "left"), field(n, "right")) {
                    // `$cfg['password'] = '…'` : la clé nomme la valeur.
                    let name = if kind(l) == "subscript_expression" { l.named_child(1).map_or("", |k| text(k, src)) } else { text(l, src) };
                    secret(name, r, src, out);
                }
            }
            "array_element_initializer" => {
                // Ses enfants nommés, lus dans le relevé.
                let mut kids = flat.children(i);
                if let (Some(k), Some(v), None) = (kids.next(), kids.next(), kids.next()) {
                    secret(text(flat.node(k), src), flat.node(v), src, out);
                }
            }
            _ => {}
        }
        // Les jetons connus (clés AWS, Stripe, GitHub…) dans n'importe quelle chaîne.
        if matches!(k, "string" | "encapsed_string") {
            known_token(n, src, out);
            return false;
        }
        true
    });
}

/// Un littéral : nombre, booléen, null, ou chaîne sans variable.
fn is_literal(n: Node, src: &[u8]) -> bool {
    match kind(n) {
        "integer" | "float" | "boolean" | "null" | "string" => true,
        "encapsed_string" => !text(n, src).contains('$'),
        "name" => matches!(text(n, src).to_ascii_lowercase().as_str(), "true" | "false" | "null"),
        "unary_op_expression" => n.named_child(0).is_some_and(|x| is_literal(x, src)),
        _ => false,
    }
}

// ---------------------------------------------------------------- comparaison laxiste d'un hash

fn loose_hash(n: Node, src: &[u8], out: &mut Vec<Finding>) {
    let Some(o) = field(n, "operator") else { return };
    let op = text(o, src);
    if !matches!(op, "==" | "!=" | "<>") {
        return;
    }
    let (Some(l), Some(r)) = (field(n, "left"), field(n, "right")) else { return };
    // Contre un littéral (null, '', 0, 'bearer'), c'est un test de présence ou de genre.
    if is_literal(l, src) || is_literal(r, src) {
        return;
    }
    // Une longueur, un nombre de… : des nombres.
    let numeric = |x: Node| kind(x) == "function_call_expression" && called(x, src).is_some_and(|f| matches!(f.as_str(), "strlen" | "mb_strlen" | "count" | "intval" | "time" | "crc32"));
    if numeric(l) || numeric(r) {
        return;
    }
    // `PDF_TYPE_TOKEN`, `$tokenKind` : la sorte d'un jeton (un nombre, un nom), pas un jeton.
    let hashy = |x: Node| {
        let t = text(x, src);
        has_word(t, HASH_WORDS) && !has_word(t, KIND_WORDS)
    };
    if hashy(l) || hashy(r) {
        out.push(Finding { range: n.byte_range(), level: Level::Warning, code: "loose-hash-compare", args: vec![op.to_string()], notes: Vec::new() });
    }
}

// ---------------------------------------------------------------- hasard prévisible

/// Ce que devient la valeur : le côté gauche de l'affectation qui la reçoit, la clé du tableau
/// qui la range, ou le nom de la fonction qui la renvoie.
fn destination(mut n: Node, src: &[u8]) -> Option<String> {
    while let Some(p) = n.parent() {
        match kind(p) {
            "assignment_expression" | "augmented_assignment_expression" => {
                return field(p, "left").map(|l| text(l, src).to_string());
            }
            "array_element_initializer" => {
                let first = p.named_child(0)?;
                return (first.id() != n.id()).then(|| text(first, src).to_string());
            }
            "property_element" | "const_element" => return p.named_child(0).map(|x| text(x, src).to_string()),
            "return_statement" => {
                let mut f = p;
                while let Some(q) = f.parent() {
                    if matches!(kind(q), "function_definition" | "method_declaration") {
                        return field(q, "name").map(|x| text(x, src).to_string());
                    }
                    if matches!(kind(q), "anonymous_function" | "arrow_function") {
                        return None;
                    }
                    f = q;
                }
                return None;
            }
            "expression_statement" | "compound_statement" | "if_statement" | "echo_statement" | "function_definition" | "method_declaration" | "program" => return None,
            _ => n = p,
        }
    }
    None
}

fn weak_random(n: Node, src: &[u8], out: &mut Vec<Finding>) {
    let f = called(n, src).unwrap_or_default();
    if let Some(dest) = destination(n, src)
        && has_word(&dest, RANDOM_WORDS)
    {
        out.push(Finding { range: n.byte_range(), level: Level::Warning, code: "weak-random", args: vec![f, dest], notes: Vec::new() });
    }
}

// ---------------------------------------------------------------- mot de passe mal haché

fn weak_password(n: Node, src: &[u8], arg: Option<Node>, out: &mut Vec<Finding>) {
    let Some(a) = arg.or_else(|| args(n).first().copied()) else { return };
    if !has_word(text(a, src), PASSWORD_WORDS) {
        return;
    }
    // Une empreinte de fichier ou un identifiant de cache dérivé du hash d'un mot de passe
    // déjà haché (`md5($row['password_hash'])`) : rien.
    if has_word(text(a, src), &["hash", "hashed"]) {
        return;
    }
    let f = called(n, src).unwrap_or_default();
    out.push(Finding { range: n.byte_range(), level: Level::Warning, code: "weak-password-hash", args: vec![f], notes: Vec::new() });
}

// ---------------------------------------------------------------- cookie sans httponly

fn insecure_cookie(n: Node, src: &[u8], out: &mut Vec<Finding>) {
    let a = args(n);
    let Some(name) = a.first() else { return };
    // Seulement un nom écrit en clair, qui dit un cookie de session ou de connexion.
    if !matches!(kind(name), "string" | "encapsed_string") || text(*name, src).contains('$') || !has_word(text(*name, src), AUTH_COOKIE) {
        return;
    }
    let httponly = match a.get(2) {
        // Tableau d'options (PHP 7.3) : `httponly` y est, ou pas.
        Some(o) if kind(o) == "array_creation_expression" => text(*o, src).to_ascii_lowercase().contains("httponly"),
        _ => a.get(6).is_some_and(|h| !matches!(text(*h, src).to_ascii_lowercase().as_str(), "false" | "0" | "null")),
    };
    // Des arguments dépliés ou nommés : on ne sait pas.
    if !httponly && !text(n, src).contains("...") && !text(n, src).contains("httponly:") {
        out.push(Finding { range: n.byte_range(), level: Level::Warning, code: "insecure-cookie", args: vec![text(*name, src).to_string()], notes: Vec::new() });
    }
}

// ---------------------------------------------------------------- envoi de fichier non contrôlé

fn unchecked_upload(n: Node, src: &[u8], out: &mut Vec<Finding>) {
    // La fonction qui contient l'appel (ou le fichier).
    let mut scope = n;
    while let Some(p) = scope.parent() {
        scope = p;
        if matches!(kind(p), "function_definition" | "method_declaration" | "anonymous_function" | "arrow_function") {
            break;
        }
    }
    // Son code sans les commentaires (« pas de contrôle d'extension » n'en est pas un).
    let mut cuts: Vec<std::ops::Range<usize>> = Vec::new();
    let mut stack = vec![scope];
    while let Some(x) = stack.pop() {
        if kind(x) == "comment" {
            cuts.push(x.byte_range());
            continue;
        }
        let mut c = x.walk();
        stack.extend(x.children(&mut c));
    }
    cuts.sort_by_key(|r| r.start);
    let mut body = String::new();
    let mut at = scope.start_byte();
    for r in cuts {
        body.push_str(&String::from_utf8_lossy(&src[at..r.start]));
        at = r.end;
    }
    body.push_str(&String::from_utf8_lossy(&src[at..scope.end_byte()]));
    let body = body.to_ascii_lowercase();
    // Le nom vient de l'utilisateur ?
    // Le nom choisi par l'utilisateur arrive-t-il dans la destination, directement ou par une
    // variable affectée dans la fonction ?
    let from_user = |t: &str| t.contains("['name']") || t.contains("[\"name\"]") || t.contains("getclientoriginalname");
    let dest = args(n).get(1).map(|d| text(*d, src).to_ascii_lowercase()).unwrap_or_default();
    let user_name = from_user(&dest)
        || dest.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$')).filter(|w| w.starts_with('$') && w.len() > 1).any(|v| {
            body.match_indices(&format!("{v} =")).any(|(i, _)| from_user(body[i..].split(';').next().unwrap_or("")))
        });
    let checked = [
        "pathinfo", "getimagesize", "finfo", "mime_content_type", "exif_imagetype", "['type']", "[\"type\"]", "extension", "preg_match", "in_array", "getclientoriginalextension", "guessextension",
        "getmimetype", "image/", "allowed", "autoris",
    ]
    .iter()
    .any(|c| body.contains(c));
    if user_name && !checked {
        out.push(Finding { range: n.byte_range(), level: Level::Warning, code: "unchecked-upload", args: vec!["move_uploaded_file".into()], notes: Vec::new() });
    }
}

// ---------------------------------------------------------------- secrets écrits en dur

/// La valeur d'une chaîne littérale sans variable, guillemets retirés.
fn literal_value(v: Node, src: &[u8]) -> Option<String> {
    match kind(v) {
        "string" => Some(text(v, src)),
        "encapsed_string" if !text(v, src).contains('$') => Some(text(v, src)),
        _ => None,
    }
    .map(|t| t.trim_matches(['\'', '"']).to_string())
}

/// Ressemble à un vrai secret : assez long, sans espace, mélange de sortes de caractères, et
/// pas un exemple, un nom de champ ni un chemin.
fn looks_secret(v: &str) -> bool {
    // Une lettre accentuée : du texte (une traduction, un libellé), pas une clé générée.
    if v.len() < 10 || !v.is_ascii() || v.chars().any(char::is_whitespace) || v.starts_with("http") || v.starts_with('/') || v.contains("://") {
        return false;
    }
    let low = v.to_ascii_lowercase();
    if ["xxx", "change", "your", "example", "exemple", "test", "dummy", "secret", "password", "todo", "fixme", "***", "...", "<", "{", "%", "env(", "getenv"].iter().any(|p| low.contains(p)) {
        return false;
    }
    let first = v.chars().next().unwrap_or(' ');
    if v.chars().all(|c| c == first) {
        return false;
    }
    let lower = v.chars().any(|c| c.is_ascii_lowercase());
    let upper = v.chars().any(|c| c.is_ascii_uppercase());
    let digit = v.chars().any(|c| c.is_ascii_digit());
    let other = v.chars().any(|c| !c.is_ascii_alphanumeric());
    // Un identifiant (user_password, passwordField) n'a ni chiffre ni mélange.
    [lower, upper, digit, other].iter().filter(|x| **x).count() >= 3 || (digit && (lower || upper) && v.len() >= 16)
}

fn secret(name: &str, value: Node, src: &[u8], out: &mut Vec<Finding>) {
    if !has_word(name, SECRET_NAMES) {
        return;
    }
    let Some(v) = literal_value(value, src) else { return };
    if looks_secret(&v) {
        let name = name.trim_matches(['\'', '"']).to_string();
        out.push(Finding { range: value.byte_range(), level: Level::Warning, code: "hardcoded-secret", args: vec![name], notes: Vec::new() });
    }
}

static KNOWN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"AKIA[0-9A-Z]{16}|sk_live_[0-9A-Za-z]{20,}|rk_live_[0-9A-Za-z]{20,}|ghp_[0-9A-Za-z]{36}|github_pat_[0-9A-Za-z_]{40,}|xox[abprs]-[0-9A-Za-z-]{10,}|AIza[0-9A-Za-z_\-]{35}|-----BEGIN (?:RSA |EC |OPENSSH |DSA )?PRIVATE KEY-----|SG\.[0-9A-Za-z_\-]{22}\.[0-9A-Za-z_\-]{43}").unwrap()
});

fn known_token(n: Node, src: &[u8], out: &mut Vec<Finding>) {
    let t = text(n, src);
    // Le jeton doit être entier : pas quatre lettres prises au milieu d'un long base64
    // (`…xAKIA…` dans un fichier encodé), où toutes les suites finissent par apparaître.
    let b = t.as_bytes();
    let whole = |m: &regex::Match| !b[..m.start()].last().is_some_and(u8::is_ascii_alphanumeric) && !b.get(m.end()).is_some_and(u8::is_ascii_alphanumeric);
    if let Some(m) = KNOWN.find_iter(t).find(|m| whole(m) && !m.as_str().to_ascii_lowercase().contains("example"))
        && !out.iter().any(|f| f.code == "hardcoded-secret" && f.range == n.byte_range())
    {
        let kind = match &m.as_str()[..3] {
            "AKI" => "AWS",
            "sk_" | "rk_" => "Stripe",
            "ghp" | "git" => "GitHub",
            "xox" => "Slack",
            "AIz" => "Google",
            "SG." => "SendGrid",
            _ => "clé privée",
        };
        out.push(Finding { range: n.byte_range(), level: Level::Warning, code: "hardcoded-secret", args: vec![kind.to_string()], notes: Vec::new() });
    }
}

#[cfg(test)]
mod tests {
    use crate::phpcheck::tests::run;

    fn hits(code: &str, which: &str) -> Vec<String> {
        run(code).into_iter().filter(|(c, _)| *c == which).map(|(_, t)| t).collect()
    }

    /// Les mots lus en place disent la même chose que leur liste.
    #[test]
    fn has_word_reads_words_in_place() {
        let lists: [&[&str]; 4] = [super::SECRET_NAMES, super::HASH_WORDS, super::PASSWORD_WORDS, &["ab", "abc", "a1", "x"]];
        let samples = [
            "", "x", "apiKey", "API_KEY", "api_key", "$apiKey", "clientSecret", "userPassword", "PASSWORD", "passwordField", "$cfg['db_pwd']", "sha256Hash", "md5", "a1B2c3", "Ab", "AbC", "ABc",
            "abcDef", "abc_def", "_abc_", "aBc", "ab12Cd", "été_mdp", "motDePasse", "mot_de_passe", "x_x", "XX", "ab__c", "a-b c", "\"secret_key\"", "AccessKey", "auth-token", "Authtoken",
            "privateKEY", "123", "12ab", "ab12", "nonce", "csrfToken", "é", "aé", "éa", "ApiKeyId", "my api key",
        ];
        for list in lists {
            for s in samples {
                assert_eq!(super::has_word(s, list), super::words(s).iter().any(|w| list.contains(&w.as_str())), "{s:?} {list:?}");
            }
        }
    }

    #[test]
    fn loose_hash_compare() {
        let src = "<?php
if ($row['token'] == $_GET['token']) {}
if (md5($pass) != $user->password_hash) {}
if ($tokenType == 'bearer') {}
if ($hash == '') {}
if (strlen($token) == $n) {}
if (hash_equals($a, $b)) {}
if ($a == $b) {}
if ($token === $other) {}
if ($v[0] == PDF_TYPE_TOKEN) {}
if ($hashKind != $expected) {}
";
        assert_eq!(hits(src, "loose-hash-compare"), vec!["$row['token'] == $_GET['token']", "md5($pass) != $user->password_hash"]);
    }

    #[test]
    fn weak_random_for_secrets() {
        let src = "<?php
$token = md5(uniqid());
$user['reset_token'] = rand(100000, 999999);
function makePassword() { return substr(str_shuffle('abcdef0123'), 0, 8); }
function genPassword() { return str_shuffle($p1 . $p2); }
$file = uniqid() . '.pdf';
$n = mt_rand(1, 6);
$salt = random_bytes(16);
";
        assert_eq!(hits(src, "weak-random"), vec!["uniqid()", "rand(100000, 999999)", "str_shuffle('abcdef0123')"]);
    }

    #[test]
    fn weak_password_hash() {
        let src = "<?php
$h = md5($password);
$h = sha1($_POST['pwd'] . $salt);
$h = hash('sha256', $motDePasse);
$k = hash('sha256', $userPassword . $salt, true);
$k = md5($email);
$c = md5($row['password_hash']);
$p = password_hash($password, PASSWORD_DEFAULT);
";
        assert_eq!(hits(src, "weak-password-hash"), vec!["md5($password)", "sha1($_POST['pwd'] . $salt)", "hash('sha256', $motDePasse)"]);
    }

    #[test]
    fn insecure_cookie() {
        let src = "<?php
setcookie('remember_token', $t, time() + 3600);
setcookie('auth', $t, ['expires' => 0, 'httponly' => true, 'secure' => true]);
setcookie('session_id', $t, 0, '/', '', true, true);
setcookie('theme', 'dark', time() + 3600);
setcookie($name, $t);
";
        assert_eq!(hits(src, "insecure-cookie"), vec!["setcookie('remember_token', $t, time() + 3600)"]);
    }

    #[test]
    fn unchecked_upload() {
        let src = "<?php
function a() { move_uploaded_file($_FILES['f']['tmp_name'], 'up/' . $_FILES['f']['name']); }
function b() { $ext = pathinfo($_FILES['f']['name'], PATHINFO_EXTENSION); if ($ext !== 'pdf') return; move_uploaded_file($_FILES['f']['tmp_name'], 'up/' . $_FILES['f']['name']); }
function d() { // aucune extension contrôlée
    move_uploaded_file($_FILES['f']['tmp_name'], 'up/' . $_FILES['f']['name']); }
function e() { $n = $_FILES['f']['name']; $png = new Tmp('sig.png'); move_uploaded_file($_FILES['f']['tmp_name'], $png->path()); }
function f() { $to = 'up/' . $_FILES['f']['name']; move_uploaded_file($_FILES['f']['tmp_name'], $to); }
function c() { move_uploaded_file($_FILES['f']['tmp_name'], 'up/' . uniqid() . '.bin'); }
";
        assert_eq!(hits(src, "unchecked-upload").len(), 3);
        assert!(hits(src, "unchecked-upload")[0].contains("'up/' . $_FILES['f']['name']"));
    }

    #[test]
    fn hardcoded_secrets() {
        let src = "<?php
const API_KEY = 'k3J9xQ2mP8vL4rT7wZ1n';
define('DB_PASSWORD', 'Sup3r-Secr3t!x');
class A { private $clientSecret = 'a8F3kL9pQ2xZ7mN4'; }
$cfg = ['password' => 'Xy7#pL2qR9'];
$aws = 'AKIAJ3K4L5M6N7P8Q9R2';
$doc = 'AKIAIOSFODNN7EXAMPLE';
$passwordField = 'user_password';
$apiKey = getenv('API_KEY');
$password = 'changeme123';
$pwd = '';
$token = $request->token;
$tr = ['Password :' => 'Contraseña:', 'Mot de passe' => 'Passwört#12'];
$blob = 'UEsDBAAAx9AKIAJ3K4L5M6N7P8Q9R2Zq8w';
";
        assert_eq!(hits(src, "hardcoded-secret"), vec!["'k3J9xQ2mP8vL4rT7wZ1n'", "'Sup3r-Secr3t!x'", "'a8F3kL9pQ2xZ7mN4'", "'Xy7#pL2qR9'", "'AKIAJ3K4L5M6N7P8Q9R2'"]);
    }

    #[test]
    fn xxe() {
        let src = "<?php
$d = new DOMDocument(); $d->loadXML($xml, LIBXML_NOENT | LIBXML_DTDLOAD);
$s = simplexml_load_string($xml);
";
        assert_eq!(hits(src, "xxe"), vec!["LIBXML_NOENT"]);
    }
}
