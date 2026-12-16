//! Lecteur SARIF 2.1.0 générique : le format commun des analyseurs de sécurité (Psalm,
//! Gitleaks, Trivy, Opengrep…), lu en constats de l'audit (`Finding`), puis en `Diagnostic`
//! pour le panneau des problèmes.
//!
//! Ce qui est lu : `ruleId` (ou `rule.id`, ou la règle d'indice `ruleIndex`), le niveau
//! (`level` du résultat, sinon `defaultConfiguration.level` de la règle ; `security-severity`
//! l'emporte quand l'un ou l'autre la donne), le message (`message.text`, ou le modèle
//! `messageStrings` de la règle et ses `arguments`), le premier emplacement physique (fichier
//! relatif à `uriBaseId`/`originalUriBaseIds` ou `file://`, région : lignes et colonnes
//! comptées à partir de 1, fin de colonne exclue), l'aide (`helpUri`), l'origine d'un flux
//! (premier pas du premier `threadFlow`) et le commit de `partialFingerprints`. Les extraits
//! (`snippet`) ne sont jamais lus : un secret n'en sort pas.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::editor::{Diagnostic, Related, Severity};

/// Gravité d'un constat, comme la donnent les outils de sécurité.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    Info,
    Low,
    Medium,
    High,
}

impl Level {
    pub fn label(self) -> &'static str {
        match self {
            Level::High => "Haute",
            Level::Medium => "Moyenne",
            Level::Low => "Basse",
            Level::Info => "Information",
        }
    }

    /// `security-severity` (CVSS, 0 à 10) : 7 et plus haute, 4 moyenne, au-dessus de 0 basse.
    pub fn from_score(score: f64) -> Level {
        if score >= 7.0 {
            Level::High
        } else if score >= 4.0 {
            Level::Medium
        } else if score > 0.0 {
            Level::Low
        } else {
            Level::Info
        }
    }

    /// `level` de SARIF : error, warning (la valeur par défaut), note, none.
    pub fn from_sarif(level: &str) -> Level {
        match level {
            "error" => Level::High,
            "note" => Level::Low,
            "none" => Level::Info,
            _ => Level::Medium,
        }
    }

    /// Dans l'éditeur : jamais une erreur rouge (le code tourne) ; un avertissement pour ce
    /// qui compte, souligné faiblement pour le reste.
    pub fn severity(self) -> Severity {
        match self {
            Level::High | Level::Medium => Severity::Warning,
            Level::Low => Severity::Weak,
            Level::Info => Severity::Info,
        }
    }
}

/// Un constat d'audit.
#[derive(Clone, Debug, PartialEq)]
pub struct Finding {
    /// L'outil (« Psalm », « Gitleaks »…) : aussi la source du diagnostic.
    pub tool: &'static str,
    pub rule: String,
    pub level: Level,
    pub message: String,
    /// Précision sur une seconde ligne : origine d'une donnée, commit…
    pub detail: Option<String>,
    /// Fichier (absolu), s'il y en a un.
    pub path: Option<PathBuf>,
    /// Ligne et colonne, à partir de 0 ; fin de colonne exclue.
    pub line: usize,
    pub col: usize,
    pub end_line: usize,
    pub end_col: usize,
    /// Adresse visée (ZAP), quand le constat n'est pas dans un fichier.
    pub url: Option<String>,
    pub help: Option<String>,
    /// Commit où il apparaît (Gitleaks).
    pub commit: Option<String>,
    /// Aussi montré dans le panneau des problèmes (le fichier existe, la ligne est la bonne).
    pub in_problems: bool,
    /// Les étapes : chemin de la donnée (`codeFlows`), positions liées (`relatedLocations`).
    pub steps: Vec<Related>,
}

impl Finding {
    /// Le diagnostic de l'éditeur : « message [règle] », puis la précision.
    pub fn diagnostic(&self) -> Diagnostic {
        let mut message = format!("{} [{}]", self.message, self.rule);
        if let Some(d) = &self.detail {
            message.push_str(&format!("\n→ {d}"));
        }
        Diagnostic { line: self.line, col: self.col, end_line: self.end_line, end_col: self.end_col.max(self.col), severity: self.level.severity(), message, source: self.tool, related: self.steps.iter().map(|r| Related { path: r.path.clone().filter(|p| Some(p) != self.path.as_ref()), ..r.clone() }).collect() }
    }
}

fn str_at<'a>(v: &'a Value, ptr: &str) -> Option<&'a str> {
    v.pointer(ptr).and_then(Value::as_str)
}

/// Un nombre, écrit en nombre ou en texte (« 8.0 » chez Trivy, 7 chez Opengrep).
fn score(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// `%20` et compagnie (les URI de SARIF sont encodées).
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(x) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16)
        {
            out.push(x);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Le chemin d'une URI de SARIF : `file:///abs`, absolue, ou relative à sa base (puis à `root`).
fn resolve(uri: &str, base_id: Option<&str>, bases: &HashMap<String, String>, root: &Path) -> Option<PathBuf> {
    if uri.is_empty() || uri.starts_with("phar:") || uri.contains("://") && !uri.starts_with("file:") {
        return None;
    }
    let strip = |u: &str| -> String {
        let u = u.strip_prefix("file://").or_else(|| u.strip_prefix("file:")).unwrap_or(u);
        // file:///C:/x sous Windows : la barre avant la lettre de lecteur tombe.
        let u = if u.len() > 2 && u.as_bytes()[0] == b'/' && u.as_bytes()[2] == b':' { &u[1..] } else { u };
        percent_decode(u)
    };
    let p = PathBuf::from(strip(uri));
    if p.is_absolute() {
        return Some(p);
    }
    let base = base_id.and_then(|b| bases.get(b)).map(|b| strip(b)).filter(|b| !b.is_empty()).map(PathBuf::from);
    let joined = match base {
        Some(b) if b.is_absolute() => b.join(&p),
        Some(b) => root.join(b).join(&p),
        None => root.join(&p),
    };
    Some(normalize(&joined))
}

/// `a/./b/../c` → `a/c`, sans toucher au disque.
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            c => out.push(c.as_os_str()),
        }
    }
    out
}

/// Le texte d'un message : `text`, sinon le modèle `id` de la règle, `{0}`… remplacés.
fn message_text(msg: &Value, rule: Option<&Value>) -> String {
    let mut text = msg.get("text").and_then(Value::as_str).map(String::from);
    if text.is_none()
        && let (Some(id), Some(rule)) = (msg.get("id").and_then(Value::as_str), rule)
    {
        text = rule.pointer(&format!("/messageStrings/{id}/text")).and_then(Value::as_str).map(String::from);
    }
    let mut text = text.unwrap_or_default();
    if let Some(args) = msg.get("arguments").and_then(Value::as_array) {
        for (i, a) in args.iter().enumerate() {
            text = text.replace(&format!("{{{i}}}"), a.as_str().unwrap_or(&a.to_string()));
        }
    }
    tidy(&text)
}

/// Une ligne lisible : Trivy met « Message: … » au milieu d'un bloc ; les liens Markdown
/// `[texte](url)` gardent leur texte.
fn tidy(text: &str) -> String {
    if let Some(line) = text.lines().find_map(|l| l.trim().strip_prefix("Message: ")) {
        return line.trim().to_string();
    }
    let first = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    static LINK: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"\[([^\]]*)\]\([^)]*\)").unwrap());
    LINK.replace_all(first, "$1").into_owned()
}

/// Lignes et colonnes d'une région (comptées de 1 dans SARIF, de 0 ici).
fn region(r: Option<&Value>) -> (usize, usize, usize, usize) {
    let n = |k: &str| r.and_then(|r| r.get(k)).and_then(Value::as_u64).map(|x| x as usize);
    let line = n("startLine").unwrap_or(1).max(1) - 1;
    let col = n("startColumn").unwrap_or(1).max(1) - 1;
    let end_line = n("endLine").map_or(line, |l| l.max(1) - 1).max(line);
    let end_col = n("endColumn").map_or(if end_line == line { col } else { 0 }, |c| c.max(1) - 1);
    (line, col, end_line, end_col)
}

/// L'identifiant court d'une règle : Opengrep la préfixe par le chemin du fichier de règles
/// (« home.moi.regles.php-eval ») ; les identifiants de Tenet n'ont pas de point.
pub fn short_rule(id: &str, tool: &str) -> String {
    if tool == "Opengrep" { id.rsplit('.').next().unwrap_or(id).to_string() } else { id.to_string() }
}

/// Les constats d'un rapport SARIF. `root` : la racine du projet (chemins relatifs).
pub fn parse(text: &str, root: &Path, tool: &'static str) -> Result<Vec<Finding>, String> {
    parse_in(text, root, root, tool)
}

/// Comme `parse`, les chemins relatifs pris depuis `base` (le dossier où l'outil a tourné :
/// `.tenet/` pour Psalm sans vendor/).
pub fn parse_in(text: &str, base: &Path, root: &Path, tool: &'static str) -> Result<Vec<Finding>, String> {
    let doc: Value = serde_json::from_str(text).map_err(|e| format!("SARIF : {e}"))?;
    let runs = doc.get("runs").and_then(Value::as_array).ok_or("SARIF : pas de « runs »")?;
    let mut out = Vec::new();
    for run in runs {
        let mut bases: HashMap<String, String> = HashMap::new();
        if let Some(m) = run.get("originalUriBaseIds").and_then(Value::as_object) {
            for (k, v) in m {
                if let Some(u) = v.get("uri").and_then(Value::as_str) {
                    bases.insert(k.clone(), u.to_string());
                }
            }
        }
        // Les règles : celles du pilote, puis des extensions (index du pilote seulement).
        let driver_rules: Vec<&Value> = run.pointer("/tool/driver/rules").and_then(Value::as_array).map(|a| a.iter().collect()).unwrap_or_default();
        let mut by_id: HashMap<&str, &Value> = HashMap::new();
        for r in driver_rules.iter().copied().chain(run.pointer("/tool/extensions").and_then(Value::as_array).into_iter().flatten().filter_map(|e| e.get("rules").and_then(Value::as_array)).flatten()) {
            if let Some(id) = r.get("id").and_then(Value::as_str) {
                by_id.entry(id).or_insert(r);
            }
        }
        for res in run.get("results").and_then(Value::as_array).into_iter().flatten() {
            if matches!(str_at(res, "/kind"), Some("pass" | "notApplicable" | "informational")) || str_at(res, "/baselineState") == Some("absent") {
                continue;
            }
            if res.get("suppressions").and_then(Value::as_array).is_some_and(|s| !s.is_empty()) {
                continue;
            }
            let index = res.get("ruleIndex").or_else(|| res.pointer("/rule/index")).and_then(Value::as_u64).map(|i| i as usize);
            let id = str_at(res, "/ruleId").or_else(|| str_at(res, "/rule/id")).map(String::from);
            let rule = id.as_deref().and_then(|i| by_id.get(i).copied()).or_else(|| index.and_then(|i| driver_rules.get(i).copied()));
            let id = id.or_else(|| rule.and_then(|r| r.get("id")).and_then(Value::as_str).map(String::from)).unwrap_or_default();
            let sev_score = score(res.pointer("/properties/security-severity")).or_else(|| score(rule.and_then(|r| r.pointer("/properties/security-severity"))));
            let lvl = str_at(res, "/level").or_else(|| rule.and_then(|r| r.pointer("/defaultConfiguration/level")).and_then(Value::as_str)).unwrap_or("warning");
            let level = sev_score.map_or_else(|| Level::from_sarif(lvl), Level::from_score);
            let mut message = res.get("message").map(|m| message_text(m, rule)).unwrap_or_default();
            if message.is_empty() {
                message = rule.and_then(|r| str_at(r, "/shortDescription/text")).map(tidy).unwrap_or_else(|| id.clone());
            }
            let phys = res.pointer("/locations/0/physicalLocation");
            let path = phys.and_then(|p| p.get("artifactLocation")).and_then(|a| {
                let uri = a.get("uri").and_then(Value::as_str)?;
                resolve(uri, a.get("uriBaseId").and_then(Value::as_str), &bases, base)
            });
            let (line, col, end_line, end_col) = region(phys.and_then(|p| p.get("region")));
            let help = rule.and_then(|r| r.get("helpUri")).and_then(Value::as_str).map(String::from);
            // L'origine d'un flux (analyse de propagation) : son premier pas, s'il est ailleurs.
            let detail = res.pointer("/codeFlows/0/threadFlows/0/locations/0/location/physicalLocation").and_then(|src| {
                let uri = str_at(src, "/artifactLocation/uri")?;
                let (sl, ..) = region(src.get("region"));
                let p = resolve(uri, str_at(src, "/artifactLocation/uriBaseId"), &bases, base);
                if p == path && sl == line {
                    return None;
                }
                Some(match p {
                    Some(p) => format!("{} {}:{}", crate::i18n::t("donnée venue de"), p.strip_prefix(root).unwrap_or(&p).display(), sl + 1),
                    // Une fonction de PHP (souche dans l'archive de Psalm) : souvent une base de données.
                    None => crate::i18n::t("donnée venue d'une fonction de PHP (base de données, fichier…)").to_string(),
                })
            });
            let commit = str_at(res, "/partialFingerprints/commitSha").map(String::from);
            let in_problems = path.as_ref().is_some_and(|p| p.starts_with(root));
            // Les étapes : le chemin de la donnée, puis les positions liées ; sans le constat lui-même.
            let flow = res.pointer("/codeFlows/0/threadFlows/0/locations").and_then(Value::as_array).into_iter().flatten().filter_map(|l| l.get("location"));
            let linked = res.get("relatedLocations").and_then(Value::as_array).into_iter().flatten();
            let mut steps: Vec<Related> = Vec::new();
            for (loc, is_flow) in flow.map(|l| (l, true)).chain(linked.map(|l| (l, false))) {
                let Some(phys) = loc.get("physicalLocation") else { continue };
                let Some(uri) = str_at(phys, "/artifactLocation/uri") else { continue };
                let Some(p) = resolve(uri, str_at(phys, "/artifactLocation/uriBaseId"), &bases, base) else { continue };
                let (l, c, el, ec) = region(phys.get("region"));
                if (Some(&p) == path.as_ref() && l == line) || steps.iter().any(|s| s.path.as_ref() == Some(&p) && s.line == l) {
                    continue;
                }
                let label = str_at(loc, "/message/text").map(tidy).filter(|m| !m.is_empty()).unwrap_or_else(|| if is_flow { crate::i18n::t("Étape du chemin de la donnée") } else { crate::i18n::t("Voir aussi") }.to_string());
                steps.push(Related { path: Some(p), line: l, col: c, end_line: el, end_col: ec, label });
                if steps.len() >= 12 {
                    break;
                }
            }
            out.push(Finding { tool, rule: short_rule(&id, tool), level, message, detail, path, line, col, end_line, end_col, url: None, help, commit, in_problems, steps });
        }
    }
    Ok(out)
}

/// Les constats d'un rapport JSON de ZAP (`zap-baseline.py -J`) : une alerte par constat,
/// à sa première adresse (les autres comptées).
pub fn parse_zap(text: &str) -> Result<Vec<Finding>, String> {
    let doc: Value = serde_json::from_str(text).map_err(|e| format!("ZAP : {e}"))?;
    let mut out = Vec::new();
    for site in doc.get("site").and_then(Value::as_array).into_iter().flatten() {
        for a in site.get("alerts").and_then(Value::as_array).into_iter().flatten() {
            let risk = a.get("riskcode").and_then(|v| v.as_str().and_then(|s| s.parse().ok()).or_else(|| v.as_u64())).unwrap_or(0);
            let level = match risk {
                3 => Level::High,
                2 => Level::Medium,
                1 => Level::Low,
                _ => Level::Info,
            };
            let instances = a.get("instances").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
            let url = instances.first().and_then(|i| i.get("uri")).and_then(Value::as_str).map(String::from).or_else(|| site.get("@name").and_then(Value::as_str).map(String::from));
            let more = instances.len().saturating_sub(1);
            let param = instances.first().and_then(|i| i.get("param")).and_then(Value::as_str).filter(|p| !p.is_empty());
            let mut detail = Vec::new();
            if let Some(p) = param {
                detail.push(format!("{} {p}", crate::i18n::t("paramètre")));
            }
            if more > 0 {
                detail.push(crate::i18n::tr!("et {} autre(s) adresse(s)", more));
            }
            let cwe = a.get("cweid").and_then(Value::as_str).filter(|c| !c.starts_with('-') && !c.is_empty());
            if let Some(c) = cwe {
                detail.push(format!("CWE-{c}"));
            }
            let help = a.get("reference").and_then(Value::as_str).and_then(|r| r.split("<p>").map(|s| s.trim_end_matches("</p>").trim()).find(|s| s.starts_with("http"))).map(String::from);
            out.push(Finding {
                tool: "ZAP",
                rule: a.get("pluginid").and_then(Value::as_str).map(|p| format!("zap-{p}")).unwrap_or_default(),
                level,
                message: a.get("alert").or_else(|| a.get("name")).and_then(Value::as_str).unwrap_or("").to_string(),
                detail: (!detail.is_empty()).then(|| detail.join(" · ")),
                path: None,
                line: 0,
                col: 0,
                end_line: 0,
                end_col: 0,
                url,
                help,
                commit: None,
                in_problems: false,
                steps: Vec::new(),
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/sarif").join(name)).unwrap()
    }

    #[test]
    fn psalm_taint_with_source() {
        let root = Path::new("/projet");
        let f = parse(&fixture("psalm.sarif"), root, "Psalm").unwrap();
        assert_eq!(f.len(), 3);
        let sql = f.iter().find(|x| x.rule == "TaintedSql").unwrap();
        assert_eq!(sql.path.as_deref(), Some(Path::new("/projet/src/report.php")));
        assert_eq!(sql.line, 183);
        assert_eq!(sql.level, Level::High);
        assert_eq!(sql.message, "Detected tainted SQL");
        assert!(sql.detail.as_deref().unwrap().contains("public/index.php:140"), "{:?}", sql.detail);
        assert_eq!(sql.help.as_deref(), Some("https://psalm.dev/244"));
        assert!(sql.in_problems);
        let d = sql.diagnostic();
        assert_eq!(crate::suppress::code_of(&d), Some("TaintedSql"));
        assert_eq!(d.severity, Severity::Warning);
        assert_eq!(d.source, "Psalm");
        // Le problème ordinaire (une note) : bas.
        let other = f.iter().find(|x| x.rule == "PossiblyNullArgument").unwrap();
        assert_eq!(other.level, Level::Low);
    }

    #[test]
    fn gitleaks_commit_no_snippet() {
        let f = parse(&fixture("gitleaks.sarif"), Path::new("/p"), "Gitleaks").unwrap();
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].rule, "private-key");
        assert_eq!(f[0].path.as_deref(), Some(Path::new("/p/deploy/cloud-init.yaml")));
        assert_eq!((f[0].line, f[0].end_line), (34, 40));
        assert_eq!(f[0].commit.as_deref(), Some("1111111111111111111111111111111111111111"));
        // Ni extrait ni valeur : le message ne dit que la règle et le fichier.
        assert!(f.iter().all(|x| !x.message.contains("REDACTED")));
        assert_eq!(f[1].line, 1055);
    }

    #[test]
    fn trivy_message_and_severity() {
        let f = parse(&fixture("trivy.sarif"), Path::new("/p"), "Trivy").unwrap();
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].rule, "DS-0002");
        assert_eq!(f[0].message, "Last USER command in Dockerfile should not be 'root'");
        assert_eq!(f[0].level, Level::High);
        assert_eq!(f[0].path.as_deref(), Some(Path::new("/p/Dockerfile")));
        assert_eq!(f[1].level, Level::Low);
        assert_eq!(f[1].path.as_deref(), Some(Path::new("/p/docker/db/Dockerfile")));
        assert_eq!(f[1].diagnostic().severity, Severity::Weak);
    }

    #[test]
    fn opengrep_short_ids_absolute_paths() {
        let f = parse(&fixture("opengrep.sarif"), Path::new("/projet"), "Opengrep").unwrap();
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].rule, "php-eval");
        assert_eq!(f[0].level, Level::High);
        assert_eq!(f[0].path.as_deref(), Some(Path::new("/projet/src/formula.php")));
        assert_eq!(f[1].rule, "php-tls-off");
        assert_eq!(f[1].level, Level::Medium);
        assert!(f[0].message.starts_with("eval()"));
    }

    #[test]
    fn zap_alerts() {
        let f = parse_zap(&fixture("zap.json")).unwrap();
        assert_eq!(f.len(), 3);
        assert_eq!(f[0].level, Level::Medium);
        assert_eq!(f[0].url.as_deref(), Some("http://localhost:8080/"));
        assert!(f[0].detail.as_deref().unwrap().contains("CWE-693"));
        assert_eq!(f[0].help.as_deref(), Some("https://developer.mozilla.org/en-US/docs/Web/HTTP/CSP"));
        assert_eq!(f[1].level, Level::Low);
        assert!(f[1].detail.as_deref().unwrap().contains("PHPSESSID"));
        assert_eq!(f[2].level, Level::Info);
        assert!(f.iter().all(|x| !x.in_problems && x.path.is_none()));
    }

    #[test]
    fn minimal_and_templated() {
        // Modèle de message, base d'URI, région absente, niveau par défaut de la règle.
        let text = r#"{"version":"2.1.0","runs":[{"tool":{"driver":{"name":"x","rules":[{"id":"R1","defaultConfiguration":{"level":"error"},"messageStrings":{"m":{"text":"{0} est mauvais"}}}]}},
          "originalUriBaseIds":{"SRC":{"uri":"file:///base/dir/"}},
          "results":[{"ruleIndex":0,"message":{"id":"m","arguments":["x"]},"locations":[{"physicalLocation":{"artifactLocation":{"uri":"a%20b.php","uriBaseId":"SRC"}}}]},
                     {"ruleId":"R1","kind":"pass","message":{"text":"ok"}},
                     {"ruleId":"R1","message":{"text":"tu"},"suppressions":[{"kind":"inSource"}]}]}]}"#;
        let f = parse(text, Path::new("/ailleurs"), "X").unwrap();
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].rule, "R1");
        assert_eq!(f[0].message, "x est mauvais");
        assert_eq!(f[0].level, Level::High);
        assert_eq!(f[0].path.as_deref(), Some(Path::new("/base/dir/a b.php")));
        assert!(!f[0].in_problems);
        assert_eq!((f[0].line, f[0].col), (0, 0));
        assert!(parse("pas du json", Path::new("/"), "X").is_err());
        // Psalm lancé depuis .tenet/ : « ../src/a.php » est dans le projet.
        let psalm = r#"{"runs":[{"tool":{"driver":{"name":"Psalm"}},"results":[{"ruleId":"TaintedShell","message":{"text":"t"},"locations":[{"physicalLocation":{"artifactLocation":{"uri":"../src/a.php"},"region":{"startLine":4}}}]}]}]}"#;
        let f = parse_in(psalm, Path::new("/p/.tenet"), Path::new("/p"), "Psalm").unwrap();
        assert_eq!(f[0].path.as_deref(), Some(Path::new("/p/src/a.php")));
        assert!(f[0].in_problems);
    }
}
