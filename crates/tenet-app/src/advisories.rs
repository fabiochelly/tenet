//! Failles connues des dépendances Composer : les paquets de `composer.lock` confrontés aux
//! avis de sécurité publics de Packagist (ce que fait `composer audit`), montrés sur la ligne
//! du paquet dans `composer.json` (dépendance directe) et dans `composer.lock`, et donc dans le
//! panneau Problèmes.
//!
//! Seuls les noms des paquets partent sur le réseau (ni nom de projet, ni chemin, ni version),
//! avec un User-Agent générique. Au plus une demande par jour et par jeu de paquets : la
//! réponse est gardée dans le dossier d'état de tenet ; la commande « Vérifier les failles des
//! dépendances » la refait tout de suite. Réglage `dependency_advisories` pour s'en passer.
//!
//! La comparaison des versions suit les contraintes de Composer telles que les avis les
//! écrivent : `>=1.0,<1.2.3|>=2.0 <2.1`, `<=7.1.7` (`|` : ou ; `,` ou espace : et).

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::editor::{Diagnostic, Severity};
use crate::i18n::tr;

/// La source des diagnostics (clé de `put_diags`).
pub const SOURCE: &str = "dépendances";
/// Le code d'inspection (`@noinspection` ne s'écrit pas dans du JSON, mais le niveau se règle).
pub const CODE: &str = "composer-advisory";
const API: &str = "https://packagist.org/api/security-advisories/";
/// Une réponse plus jeune est réutilisée telle quelle.
const FRESH: Duration = Duration::from_secs(24 * 3600);

// ---------------------------------------------------------------- composer.lock

/// Un paquet installé, tel que `composer.lock` le fixe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Locked {
    pub name: String,
    pub version: String,
}

/// Les paquets de `composer.lock` (`packages` et `packages-dev`).
pub fn parse_lock(text: &str) -> Vec<Locked> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else { return Vec::new() };
    let mut out = Vec::new();
    for key in ["packages", "packages-dev"] {
        for p in v.get(key).and_then(|x| x.as_array()).into_iter().flatten() {
            if let (Some(name), Some(version)) = (p.get("name").and_then(|x| x.as_str()), p.get("version").and_then(|x| x.as_str())) {
                out.push(Locked { name: name.to_lowercase(), version: version.to_string() });
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out.dedup_by(|a, b| a.name == b.name);
    out
}

// ---------------------------------------------------------------- avis de Packagist

/// Un avis de sécurité, tel que l'API de Packagist le donne.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Advisory {
    #[serde(default)]
    pub advisory_id: String,
    pub package_name: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub link: Option<String>,
    #[serde(default)]
    pub cve: Option<String>,
    #[serde(default)]
    pub affected_versions: String,
    #[serde(default)]
    pub severity: Option<String>,
    #[serde(default)]
    pub remote_id: Option<String>,
}

/// La réponse de l'API : `{"advisories": {"vendor/pkg": [ … ]}}` (un tableau vide quand il
/// n'y a rien, parfois `[]` à la place de l'objet).
pub fn parse_response(text: &str) -> Result<Vec<Advisory>, String> {
    let v: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let Some(all) = v.get("advisories") else { return Err("réponse inattendue (pas de « advisories »)".into()) };
    let mut out = Vec::new();
    if let Some(map) = all.as_object() {
        for list in map.values() {
            for a in list.as_array().into_iter().flatten() {
                if let Ok(a) = serde_json::from_value::<Advisory>(a.clone()) {
                    out.push(a);
                }
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- versions

/// Une version normalisée : quatre nombres, puis la stabilité (dev < alpha < beta < RC <
/// stable < patch) et son numéro.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ver {
    parts: [u64; 4],
    stability: u8,
    n: u64,
}

impl Ord for Ver {
    fn cmp(&self, o: &Self) -> Ordering {
        self.parts.cmp(&o.parts).then(self.stability.cmp(&o.stability)).then(self.n.cmp(&o.n))
    }
}

impl PartialOrd for Ver {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

/// `v1.2.3`, `1.2`, `2.0.0-beta2`, `1.0-RC1`, `6.11.2` ; `None` pour une branche (`dev-master`,
/// `1.x-dev`) : sa version n'est pas comparable.
fn parse_version(s: &str) -> Option<Ver> {
    let s = s.trim().trim_start_matches(['v', 'V']);
    if s.is_empty() || s.starts_with("dev-") || s.ends_with("-dev") || s.contains(".x") || s == "*" {
        return None;
    }
    let (nums, suffix) = match s.find(['-', '+']) {
        Some(i) => (&s[..i], &s[i + 1..]),
        None => {
            // `1.0.0beta1`, `2.0RC1` : le suffixe collé aux chiffres.
            let i = s.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(s.len());
            (&s[..i], &s[i..])
        }
    };
    let mut parts = [0u64; 4];
    let mut count = 0;
    for (k, p) in nums.split('.').enumerate() {
        if k >= 4 {
            break;
        }
        parts[k] = p.parse().ok()?;
        count += 1;
    }
    if count == 0 {
        return None;
    }
    let suffix = suffix.to_ascii_lowercase();
    let suffix = suffix.trim_start_matches(['.', '-', '_']);
    let digits = suffix.trim_start_matches(|c: char| c.is_ascii_alphabetic()).trim_start_matches(['.', '-', '_']);
    let word = &suffix[..suffix.len() - suffix.trim_start_matches(|c: char| c.is_ascii_alphabetic()).len()];
    let stability = match word {
        "" => 4,
        "dev" => 0,
        "alpha" | "a" => 1,
        "beta" | "b" => 2,
        "rc" => 3,
        "patch" | "pl" | "p" => 5,
        _ => 4,
    };
    Some(Ver { parts, stability, n: digits.parse().unwrap_or(0) })
}

/// Une comparaison élémentaire (`>=1.2`, `<2.0.0`, `!=1.3`, `1.4`).
fn satisfies(v: Ver, cond: &str) -> Option<bool> {
    let cond = cond.trim();
    if cond.is_empty() || cond == "*" {
        return Some(true);
    }
    let (op, rest) = ["<=", ">=", "!=", "==", "<", ">", "="].iter().find_map(|op| cond.strip_prefix(op).map(|r| (*op, r))).unwrap_or(("=", cond));
    let other = parse_version(rest)?;
    let o = v.cmp(&other);
    Some(match op {
        "<=" => o != Ordering::Greater,
        ">=" => o != Ordering::Less,
        "<" => o == Ordering::Less,
        ">" => o == Ordering::Greater,
        "!=" => o != Ordering::Equal,
        _ => o == Ordering::Equal,
    })
}

/// Les conditions d'une branche (`>=2.0,<2.1` ou `>=2.0 <2.1`) ; `>= 2.0` (espace après
/// l'opérateur) est recollé.
fn conditions(branch: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for tok in branch.split([',', ' ']).map(str::trim).filter(|t| !t.is_empty()) {
        match out.last_mut() {
            Some(last) if ["<", "<=", ">", ">=", "=", "==", "!="].contains(&last.as_str()) => last.push_str(tok),
            _ => out.push(tok.to_string()),
        }
    }
    out
}

/// La version installée tombe-t-elle dans la plage de l'avis ? `None` : version ou
/// contrainte illisible (branche de développement…), rien n'est affirmé.
pub fn affected(version: &str, constraint: &str) -> Option<bool> {
    let v = parse_version(version)?;
    let mut any = false;
    for branch in constraint.split('|').map(str::trim).filter(|b| !b.is_empty()) {
        let mut all = true;
        for c in conditions(branch) {
            if !satisfies(v, &c)? {
                all = false;
                break;
            }
        }
        if all {
            any = true;
        }
    }
    Some(any)
}

/// La première version corrigée de la branche qui contient la version installée : la borne
/// `<X` (« X »), ou `<=X` (« après X »).
pub fn fixed_in(version: &str, constraint: &str) -> Option<String> {
    let v = parse_version(version)?;
    for branch in constraint.split('|') {
        let conds = conditions(branch);
        if !conds.iter().all(|c| satisfies(v, c) == Some(true)) {
            continue;
        }
        for c in &conds {
            if let Some(x) = c.strip_prefix("<=") {
                return Some(tr!("après {}", x.trim()));
            }
            if let Some(x) = c.strip_prefix('<') {
                return Some(x.trim().to_string());
            }
        }
    }
    None
}

// ---------------------------------------------------------------- constats

/// Un paquet installé touché par un avis.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub package: String,
    pub version: String,
    pub advisory: Advisory,
    pub fixed: Option<String>,
}

pub fn hits(locked: &[Locked], advisories: &[Advisory]) -> Vec<Hit> {
    let mut out = Vec::new();
    for a in advisories {
        let name = a.package_name.to_lowercase();
        let Some(l) = locked.iter().find(|l| l.name == name) else { continue };
        if affected(&l.version, &a.affected_versions) == Some(true) {
            out.push(Hit { package: l.name.clone(), version: l.version.clone(), advisory: a.clone(), fixed: fixed_in(&l.version, &a.affected_versions) });
        }
    }
    // Les plus graves d'abord, puis par paquet.
    out.sort_by(|a, b| rank(&b.advisory).cmp(&rank(&a.advisory)).then(a.package.cmp(&b.package)));
    out
}

fn rank(a: &Advisory) -> u8 {
    match a.severity.as_deref().map(str::to_ascii_lowercase).as_deref() {
        Some("critical") => 4,
        Some("high") => 3,
        Some("medium") | Some("moderate") => 2,
        Some("low") => 1,
        _ => 2,
    }
}

fn severity(a: &Advisory) -> Severity {
    if rank(a) >= 3 { Severity::Error } else { Severity::Warning }
}

fn advisory_id(a: &Advisory) -> String {
    a.cve.clone().or_else(|| a.remote_id.clone().filter(|r| r.starts_with("GHSA-"))).unwrap_or_else(|| a.advisory_id.clone())
}

fn fix_note(h: &Hit) -> String {
    match &h.fixed {
        Some(f) => tr!("corrigée en {} : mettre à jour avec composer update {}", f, h.package),
        None => t_no_fix().to_string(),
    }
}

/// Le message d'un paquet : ses avis (les plus graves d'abord), chacun avec son identifiant
/// (CVE, sinon GHSA), sa gravité et sa version corrigée, et le lien du plus grave.
fn message(group: &[&Hit]) -> String {
    let h = group[0];
    let a = &h.advisory;
    let level = a.severity.as_deref().map(|s| format!(", {s}")).unwrap_or_default();
    if group.len() == 1 {
        let mut m = tr!("{} {} : faille connue — {} ({}{}) [{}]", h.package, h.version, a.title, advisory_id(a), level, CODE);
        m.push_str(&format!("\n→ {}", fix_note(h)));
        if let Some(l) = &a.link {
            m.push_str(&format!("\n→ {l}"));
        }
        return m;
    }
    let mut m = tr!("{} {} : {} failles connues, la plus grave : {} ({}{}) [{}]", h.package, h.version, group.len(), a.title, advisory_id(a), level, CODE);
    // La version qui corrige tout : la plus haute des versions corrigées.
    let best = group.iter().filter_map(|h| h.fixed.as_deref()).filter_map(|f| parse_version(f).map(|v| (v, f))).max_by(|x, y| x.0.cmp(&y.0)).map(|(_, f)| f.to_string());
    match best {
        Some(f) if group.iter().all(|h| h.fixed.is_some()) => m.push_str(&format!("\n→ {}", tr!("toutes corrigées en {} : mettre à jour avec composer update {}", f, h.package))),
        _ => m.push_str(&format!("\n→ {}", fix_note(h))),
    }
    if let Some(l) = &a.link {
        m.push_str(&format!("\n→ {l}"));
    }
    for x in group.iter().skip(1).take(8) {
        let lv = x.advisory.severity.as_deref().map(|s| format!(", {s}")).unwrap_or_default();
        m.push_str(&format!("\n→ {} ({}{})", x.advisory.title, advisory_id(&x.advisory), lv));
    }
    if group.len() > 9 {
        m.push_str(&format!("\n→ {}", tr!("… et {} autre(s)", group.len() - 9)));
    }
    m
}

fn t_no_fix() -> &'static str {
    crate::i18n::t("aucune version corrigée connue pour cette branche")
}

/// La ligne (depuis 0) et la colonne du nom du paquet entre guillemets suivi de `key_after`
/// (`:` dans composer.json, absent dans composer.lock où l'on cherche `"name": "x"`).
fn find_line(text: &str, needle: &str) -> Option<(usize, usize)> {
    let lower = text.to_lowercase();
    let at = lower.find(needle)?;
    let line = lower[..at].matches('\n').count();
    let start = lower[..at].rfind('\n').map_or(0, |i| i + 1);
    Some((line, text[start..at].chars().count()))
}

/// Les diagnostics d'un fichier : `composer.json` (seulement les dépendances directes, sur
/// leur ligne dans `require`) ou `composer.lock` (chaque paquet touché, sur son nom).
pub fn diagnostics(file: &Path, text: &str, hits: &[Hit]) -> Vec<Diagnostic> {
    let lock = file.file_name().is_some_and(|n| n == "composer.lock");
    let mut out = Vec::new();
    // Un constat par paquet (les avis sont déjà triés du plus grave au moins grave).
    let mut groups: Vec<Vec<&Hit>> = Vec::new();
    for h in hits {
        match groups.iter_mut().find(|g| g[0].package == h.package) {
            Some(g) => g.push(h),
            None => groups.push(vec![h]),
        }
    }
    for group in &groups {
        let h = group[0];
        let found = if lock {
            find_line(text, &format!("\"name\": \"{}\"", h.package)).map(|(l, c)| (l, c + 9))
        } else {
            find_line(text, &format!("\"{}\":", h.package)).map(|(l, c)| (l, c + 1))
        };
        let Some((line, col)) = found else { continue };
        let end_col = col + h.package.chars().count();
        out.push(Diagnostic { line, col, end_line: line, end_col, severity: severity(&h.advisory), message: message(group), source: SOURCE, related: Vec::new() });
    }
    out
}

// ---------------------------------------------------------------- demande et cache

#[derive(Serialize, Deserialize, Default)]
struct Cache {
    /// Secondes depuis 1970.
    fetched: u64,
    packages: Vec<String>,
    advisories: Vec<Advisory>,
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn cache_file(root: &Path) -> Option<PathBuf> {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in root.to_string_lossy().bytes() {
        h = (h ^ b as u64).wrapping_mul(0x100000001b3);
    }
    crate::platform::state_dir().map(|d| d.join("tenet").join("advisories").join(format!("{h:016x}.json")))
}

/// Le corps d'un POST `application/x-www-form-urlencoded` : `packages[]=a&packages[]=b`.
fn form_body(names: &[String]) -> String {
    let enc = |s: &str| s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect::<String>();
    names.iter().map(|n| format!("packages%5B%5D={}", enc(n))).collect::<Vec<_>>().join("&")
}

fn fetch(names: &[String]) -> Result<Vec<Advisory>, String> {
    let client = reqwest::blocking::Client::builder().timeout(Duration::from_secs(20)).user_agent("tenet").build().map_err(|e| e.to_string())?;
    let resp = client.post(API).header("content-type", "application/x-www-form-urlencoded").body(form_body(names)).send().map_err(|e| e.to_string())?;
    let status = resp.status();
    let text = resp.text().map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!("Packagist : HTTP {}", status.as_u16()));
    }
    parse_response(&text)
}

/// Le résultat d'une vérification.
#[derive(Clone, Debug)]
pub struct Report {
    pub root: PathBuf,
    pub hits: Vec<Hit>,
    pub packages: usize,
    /// Vrai : relu dans le cache (pas de réseau).
    pub cached: bool,
    /// Demandée explicitement (commande) : le résultat s'annonce même s'il est vide.
    pub forced: bool,
}

fn check(root: &Path, force: bool) -> Result<Option<Report>, String> {
    let Ok(lock) = std::fs::read_to_string(root.join("composer.lock")) else { return Ok(None) };
    let locked = parse_lock(&lock);
    if locked.is_empty() {
        return Ok(None);
    }
    let names: Vec<String> = locked.iter().map(|l| l.name.clone()).collect();
    let file = cache_file(root);
    let cached: Option<Cache> = file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| serde_json::from_str(&t).ok());
    let fresh = cached.as_ref().filter(|c| !force && c.packages == names && now_secs().saturating_sub(c.fetched) < FRESH.as_secs());
    let (advisories, from_cache) = match fresh {
        Some(c) => (c.advisories.clone(), true),
        None => {
            let list = fetch(&names)?;
            if let Some(f) = &file {
                let _ = std::fs::create_dir_all(f.parent().unwrap_or(Path::new(".")));
                let c = Cache { fetched: now_secs(), packages: names.clone(), advisories: list.clone() };
                let _ = std::fs::write(f, serde_json::to_string(&c).unwrap_or_default());
            }
            (list, false)
        }
    };
    Ok(Some(Report { root: root.to_path_buf(), hits: hits(&locked, &advisories), packages: names.len(), cached: from_cache, forced: force }))
}

/// La vérification en arrière-plan : une fois par projet (à l'ouverture), ou sur demande.
#[derive(Default)]
pub struct Checker {
    rx: Option<Receiver<Result<Option<Report>, String>>>,
    started: Option<PathBuf>,
    /// `composer.lock` existe-t-il ? Le projet, la recherche en cours (None : finie, il n'y est
    /// pas) et son heure.
    probe: Option<(PathBuf, Option<Receiver<bool>>, std::time::Instant)>,
    pub last: Option<Report>,
    /// La dernière vérification a été demandée (commande) : ses erreurs s'annoncent.
    pub forced: bool,
}

impl Checker {
    /// À appeler à chaque image : lance la vérification du projet une fois (si activée et si
    /// `composer.lock` existe : cherché sur un autre fil, au plus toutes les 30 s).
    pub fn ensure(&mut self, ctx: &egui::Context, root: &Path, enabled: bool) {
        if !enabled || self.started.as_deref() == Some(root) {
            return;
        }
        match &mut self.probe {
            Some((r, rx, at)) if r == root => match rx {
                Some(found) => match found.try_recv() {
                    Ok(true) => {
                        self.probe = None;
                        self.start(ctx, root, false);
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                    _ => *rx = None,
                },
                None if at.elapsed() > std::time::Duration::from_secs(30) => self.probe = None,
                None => {}
            },
            _ => {
                let lock = root.join("composer.lock");
                let rx = crate::offdisk::read(Some(ctx), move || lock.is_file(), |found| *found);
                self.probe = Some((root.to_path_buf(), Some(rx), std::time::Instant::now()));
            }
        }
    }

    /// Relance tout de suite, sans le cache (commande « Vérifier les failles des dépendances »).
    pub fn force(&mut self, ctx: &egui::Context, root: &Path) {
        self.start(ctx, root, true);
    }

    fn start(&mut self, ctx: &egui::Context, root: &Path, force: bool) {
        self.started = Some(root.to_path_buf());
        self.forced = force;
        let (tx, rx) = channel();
        self.rx = Some(rx);
        let (root, ctx) = (root.to_path_buf(), ctx.clone());
        std::thread::Builder::new()
            .name("tenet-advisories".into())
            .spawn(move || {
                let _ = tx.send(check(&root, force));
                ctx.request_repaint();
            })
            .ok();
    }

    /// Le résultat arrivé, une fois.
    pub fn poll(&mut self) -> Option<Result<Option<Report>, String>> {
        let r = self.rx.as_ref()?.try_recv().ok()?;
        self.rx = None;
        if let Ok(Some(rep)) = &r {
            self.last = Some(rep.clone());
        }
        Some(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_and_ranges() {
        assert_eq!(affected("7.10.0", "<7.17.4|>=8.0.0,<8.6.4"), Some(true));
        assert_eq!(affected("7.17.4", "<7.17.4|>=8.0.0,<8.6.4"), Some(false));
        assert_eq!(affected("8.1.0", "<7.17.4|>=8.0.0,<8.6.4"), Some(true));
        assert_eq!(affected("v8.2.6", "<=7.1.7"), Some(false));
        assert_eq!(affected("7.1.7", "<=7.1.7"), Some(true));
        assert_eq!(affected("3.359.8", ">=3.148.0 <=3.383.0"), Some(true));
        assert_eq!(affected("3.383.1", ">=3.148.0 <=3.383.0"), Some(false));
        assert_eq!(affected("v2.5.0", ">=2,<2.5.1|<1.24.1"), Some(true));
        assert_eq!(affected("v9.99.100", "<2.0"), Some(false));
        assert_eq!(affected("2.0", "<2.0.1"), Some(true));
        assert_eq!(affected("2.0.0-beta2", "<2.0.0"), Some(true));
        assert_eq!(affected("2.0.0-RC1", ">=2.0.0-beta1,<2.0.0-RC2"), Some(true));
        assert_eq!(affected("2.0.0", ">= 2.0.0, < 2.1"), Some(true));
        assert_eq!(affected("5.2.0", ">=4.0.0,<=5.9.0|>=3.3.0,<=3.10.7|<=1.30.6"), Some(true));
        assert_eq!(affected("dev-master", "<1.0"), None);
        assert_eq!(fixed_in("7.10.0", "<7.17.4|>=8.0.0,<8.6.4").as_deref(), Some("7.17.4"));
        assert_eq!(fixed_in("8.1.0", "<7.17.4|>=8.0.0,<8.6.4").as_deref(), Some("8.6.4"));
        assert!(fixed_in("2.6.4", "<=2.6.10").is_some_and(|s| s.contains("2.6.10")));
    }

    const LOCK: &str = r#"{
    "packages": [
        {
            "name": "guzzlehttp/guzzle",
            "version": "7.10.0"
        },
        {
            "name": "mpdf/mpdf",
            "version": "v8.2.6"
        }
    ],
    "packages-dev": [
        {
            "name": "phpunit/phpunit",
            "version": "dev-main"
        }
    ]
}"#;

    const RESPONSE: &str = r#"{"advisories":{"guzzlehttp/guzzle":[{"advisoryId":"PKSA-3vmw-783p-b41f","packageName":"guzzlehttp/guzzle","remoteId":"GHSA-q8xj-qg45-4pvq","title":"Response header lines misread","link":"https://github.com/guzzle/guzzle/security/advisories/GHSA-q8xj-qg45-4pvq","cve":null,"affectedVersions":"<7.17.4|>=8.0.0,<8.6.4","source":"GitHubRepository","reportedAt":"2026-12-07 03:07:02","composerRepository":"https://packagist.org","severity":"low","sources":[]}],"mpdf/mpdf":[{"advisoryId":"PKSA-7967-nbfd-sbj6","packageName":"mpdf/mpdf","remoteId":"GHSA-3cwc-m7c2-qr86","title":"mPDF Unsafe Deserialization","link":"https://github.com/advisories/GHSA-3cwc-m7c2-qr86","cve":"CVE-2019-1000005","affectedVersions":"<=7.1.7","severity":"high"}],"phpunit/phpunit":[{"packageName":"phpunit/phpunit","title":"x","affectedVersions":"<9"}]}}"#;

    #[test]
    fn lock_response_and_hits() {
        let locked = parse_lock(LOCK);
        assert_eq!(locked.len(), 3);
        let adv = parse_response(RESPONSE).unwrap();
        assert_eq!(adv.len(), 3);
        assert!(parse_response(r#"{"advisories":[]}"#).unwrap().is_empty());
        let h = hits(&locked, &adv);
        // mPDF 8.2.6 est hors de « <=7.1.7 » ; phpunit en dev-main : rien d'affirmé.
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].package, "guzzlehttp/guzzle");
        assert_eq!(h[0].fixed.as_deref(), Some("7.17.4"));
        let lock_diags = diagnostics(Path::new("/p/composer.lock"), LOCK, &h);
        assert_eq!(lock_diags.len(), 1);
        assert_eq!(lock_diags[0].line, 3);
        assert_eq!(&LOCK.lines().nth(3).unwrap()[lock_diags[0].col..lock_diags[0].end_col], "guzzlehttp/guzzle");
        assert!(lock_diags[0].message.contains("[composer-advisory]") && lock_diags[0].message.contains("7.17.4"));
        let json = "{\n    \"require\": {\n        \"php\": \">=8.3\",\n        \"guzzlehttp/guzzle\": \"^7.0\"\n    }\n}";
        let d = diagnostics(Path::new("/p/composer.json"), json, &h);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].line, 3);
        assert_eq!(&json.lines().nth(3).unwrap()[d[0].col..d[0].end_col], "guzzlehttp/guzzle");
        assert_eq!(d[0].severity, Severity::Warning);
        // Deux avis sur un paquet : un seul constat, au niveau du plus grave.
        let mut two = h.clone();
        let mut worse = h[0].clone();
        worse.advisory.severity = Some("high".into());
        worse.advisory.title = "Pire".into();
        worse.fixed = Some("7.18.0".into());
        two.insert(0, worse);
        let d = diagnostics(Path::new("/p/composer.json"), json, &two);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].severity, Severity::Error);
        assert!(d[0].message.contains("Pire") && d[0].message.contains("7.18.0") && d[0].message.contains("Response header"), "{}", d[0].message);
    }

    #[test]
    fn form_body_is_encoded() {
        assert_eq!(form_body(&["a/b".into(), "c-d/e.f".into()]), "packages%5B%5D=a%2Fb&packages%5B%5D=c-d%2Fe.f");
    }

    /// Les paquets de crmchelly confrontés à une vraie réponse de Packagist enregistrée :
    /// TENET_ADVISORIES_LOCK=composer.lock TENET_ADVISORIES_JSON=réponse.json
    #[test]
    #[ignore]
    fn real_project() {
        let (Ok(lock), Ok(resp)) = (std::env::var("TENET_ADVISORIES_LOCK"), std::env::var("TENET_ADVISORIES_JSON")) else { return };
        let locked = parse_lock(&std::fs::read_to_string(lock).unwrap());
        let adv = parse_response(&std::fs::read_to_string(resp).unwrap()).unwrap();
        let h = hits(&locked, &adv);
        println!("{} paquets, {} avis, {} touchent les versions installées", locked.len(), adv.len(), h.len());
        for x in &h {
            println!("{:<28} {:<10} {:<9} {} → {}", x.package, x.version, x.advisory.severity.clone().unwrap_or_default(), x.advisory.title, x.fixed.clone().unwrap_or_default());
        }
    }
}
