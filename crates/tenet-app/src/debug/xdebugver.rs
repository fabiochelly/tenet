//! Quelle version d'Xdebug pour quel PHP (d'après https://xdebug.org/docs/compat et les
//! versions publiées sur PECL), et comment l'installer : Dockerfile, paquet de la
//! distribution, pecl ou brew, DLL de Windows.

use crate::i18n::{t, tr};

/// Une branche d'Xdebug : (branche, dernière version stable sur PECL, PHP le plus ancien, PHP
/// le plus récent). La plus récente d'abord. Sans version stable : préversion seulement.
pub const BRANCHES: &[(&str, Option<&str>, (u32, u32), (u32, u32))] = &[
    ("3.6", None, (8, 2), (8, 6)),
    ("3.5", Some("3.5.3"), (8, 0), (8, 5)),
    ("3.4", Some("3.4.7"), (8, 0), (8, 4)),
    ("3.3", Some("3.3.2"), (8, 0), (8, 3)),
    ("3.2", Some("3.2.2"), (8, 0), (8, 2)),
    ("3.1", Some("3.1.6"), (7, 2), (8, 1)),
    ("3.0", Some("3.0.4"), (7, 2), (8, 0)),
    ("2.9", Some("2.9.8"), (7, 1), (7, 4)),
    ("2.8", Some("2.8.1"), (7, 0), (7, 4)),
    ("2.5", Some("2.5.5"), (5, 5), (7, 1)),
    ("2.4", Some("2.4.1"), (5, 4), (7, 0)),
    ("2.2", Some("2.2.7"), (5, 3), (5, 6)),
];

/// « 8.5.13 » → (8, 5).
pub fn major_minor(v: &str) -> Option<(u32, u32)> {
    let mut it = v.trim().split(|c: char| !c.is_ascii_digit());
    Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?))
}

/// La version d'Xdebug à prendre pour ce PHP.
#[derive(Clone, Debug, PartialEq)]
pub struct Pick {
    pub branch: &'static str,
    /// La version exacte à épingler ; None : la branche n'a que des préversions.
    pub version: Option<&'static str>,
}

impl Pick {
    /// L'argument de `pecl install`.
    pub fn pecl(&self) -> String {
        match self.version {
            Some(v) => format!("xdebug-{v}"),
            None => "xdebug-beta".into(),
        }
    }

    /// Pour l'affichage : « 3.5.3 » ou « 3.6 (préversion) ».
    pub fn label(&self) -> String {
        match self.version {
            Some(v) => v.to_string(),
            None => tr!("{} (préversion)", self.branch),
        }
    }
}

/// La branche stable la plus récente qui prend ce PHP ; à défaut, une préversion.
pub fn recommended(php: &str) -> Option<Pick> {
    let p = major_minor(php)?;
    let fits = |b: &&(&str, Option<&str>, (u32, u32), (u32, u32))| b.2 <= p && p <= b.3;
    BRANCHES.iter().filter(fits).find(|b| b.1.is_some()).or_else(|| BRANCHES.iter().find(fits)).map(|b| Pick { branch: b.0, version: b.1 })
}

/// Cette version d'Xdebug prend-elle ce PHP ? Une branche plus récente que la table : oui.
pub fn compatible(php: &str, xdebug: &str) -> bool {
    let (Some(p), Some(x)) = (major_minor(php), major_minor(xdebug)) else { return true };
    match BRANCHES.iter().find(|b| major_minor(b.0) == Some(x)) {
        Some(b) => b.2 <= p && p <= b.3,
        None => major_minor(BRANCHES[0].0).is_some_and(|newest| x > newest),
    }
}

/// Comment PHP a été compilé sous Windows (`php -i`) : le nom de la DLL en dépend.
#[derive(Clone, Debug, PartialEq)]
pub struct WinBuild {
    pub php: (u32, u32),
    pub ts: bool,
    /// « vs17 », « vs16 », « vc15 ».
    pub vs: String,
    pub x64: bool,
}

/// Lit `PHP Version`, `PHP Extension Build => API20240924,NTS,VS17` et `Architecture => x64`
/// dans la sortie de `php -i`.
pub fn win_build(phpi: &str) -> Option<WinBuild> {
    let field = |k: &str| phpi.lines().find_map(|l| l.split_once("=>").filter(|(a, _)| a.trim() == k).map(|(_, b)| b.trim().to_string()));
    let php = major_minor(&field("PHP Version")?)?;
    let build = field("PHP Extension Build")?;
    let parts: Vec<&str> = build.split(',').map(str::trim).collect();
    let ts = parts.iter().any(|p| p.eq_ignore_ascii_case("TS"));
    let vs = parts.iter().find(|p| p.len() > 2 && (p[..2].eq_ignore_ascii_case("VS") || p[..2].eq_ignore_ascii_case("VC")))?.to_ascii_lowercase();
    let x64 = field("Architecture").is_none_or(|a| a.contains("64"));
    Some(WinBuild { php, ts, vs, x64 })
}

/// php_xdebug-3.5.3-8.5-vs17-nts-x86_64.dll
pub fn dll_name(xdebug: &str, b: &WinBuild) -> String {
    format!("php_xdebug-{xdebug}-{}.{}-{}-{}{}.dll", b.php.0, b.php.1, b.vs, if b.ts { "ts" } else { "nts" }, if b.x64 { "-x86_64" } else { "" })
}

pub fn dll_url(name: &str) -> String {
    format!("https://xdebug.org/files/{name}")
}

/// Les réglages à monter dans le conteneur (requêtes web).
pub fn ini(client_host: &str, port: u16) -> String {
    format!("zend_extension=xdebug\nxdebug.mode=debug\nxdebug.start_with_request=yes\nxdebug.client_host={client_host}\nxdebug.client_port={port}\nxdebug.connect_timeout_ms=200\nxdebug.log_level=0\n")
}

/// Le morceau de Dockerfile : une étape `app-dev` au-dessus de l'image de production.
pub fn dockerfile(pick: &Pick, alpine: bool) -> String {
    let deps = if alpine { "RUN apk add --no-cache $PHPIZE_DEPS linux-headers \\\n && " } else { "RUN " };
    format!(
        "# {}\nFROM app AS app-dev\n{deps}pecl install {} \\\n && docker-php-ext-enable xdebug\n",
        t("Étape réservée au développement : l'image de production (app) ne change pas."),
        pick.pecl()
    )
}

/// Le morceau de compose (docker-compose.dev.yml ou override).
pub fn compose(service: &str) -> String {
    format!("services:\n  {service}:\n    build:\n      target: app-dev\n    volumes:\n      - ./docker/local/xdebug.ini:/usr/local/etc/php/conf.d/99-xdebug.ini:ro\n")
}

/// La commande d'installation pour la distribution (`/etc/os-release`).
pub fn linux_package(os_release: &str, php: (u32, u32)) -> String {
    let field = |k: &str| os_release.lines().find_map(|l| l.strip_prefix(k).and_then(|r| r.strip_prefix('='))).map(|v| v.trim_matches('"').to_lowercase()).unwrap_or_default();
    let ids = format!("{} {}", field("ID"), field("ID_LIKE"));
    let has = |w: &str| ids.split_whitespace().any(|i| i == w);
    let (ma, mi) = php;
    if has("arch") {
        "sudo pacman -S xdebug".into()
    } else if has("debian") || has("ubuntu") {
        format!("sudo apt install php{ma}.{mi}-xdebug")
    } else if has("fedora") || has("rhel") || has("centos") {
        "sudo dnf install php-pecl-xdebug3".into()
    } else if has("suse") || has("opensuse") {
        format!("sudo zypper install php{ma}-xdebug")
    } else if has("alpine") {
        format!("sudo apk add php{ma}{mi}-pecl-xdebug")
    } else {
        "sudo pecl install xdebug".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_xdebug_version_for_php() {
        assert_eq!(recommended("8.5.13"), Some(Pick { branch: "3.5", version: Some("3.5.3") }));
        assert_eq!(recommended("8.4.1").unwrap().pecl(), "xdebug-3.5.3");
        assert_eq!(recommended("7.4.33").unwrap().version, Some("3.1.6"));
        assert_eq!(recommended("7.0.1").unwrap().version, Some("2.8.1"));
        assert_eq!(recommended("8.6.0"), Some(Pick { branch: "3.6", version: None }));
        assert_eq!(recommended("8.6.0").unwrap().pecl(), "xdebug-beta");
        assert_eq!(recommended("x"), None);
        assert!(compatible("8.5.13", "3.5.3"));
        assert!(!compatible("8.5.13", "3.4.7"));
        assert!(!compatible("7.4.0", "3.2.0"));
        assert!(compatible("8.6.0", "3.7.0"));
    }

    #[test]
    fn the_windows_dll_name() {
        let phpi = "PHP Version => 8.5.1\nCompiler => Visual C++ 2022\nArchitecture => x64\nPHP Extension Build => API20250925,NTS,VS17\n";
        let b = win_build(phpi).unwrap();
        assert_eq!(b, WinBuild { php: (8, 5), ts: false, vs: "vs17".into(), x64: true });
        assert_eq!(dll_name("3.5.3", &b), "php_xdebug-3.5.3-8.5-vs17-nts-x86_64.dll");
        let b = win_build("PHP Version => 7.4.33\nArchitecture => x86\nPHP Extension Build => API20190902,TS,VC15\n").unwrap();
        assert_eq!(dll_name("3.1.6", &b), "php_xdebug-3.1.6-7.4-vc15-ts.dll");
        assert_eq!(dll_url("a.dll"), "https://xdebug.org/files/a.dll");
    }

    #[test]
    fn the_distribution_package() {
        assert_eq!(linux_package("ID=arch\n", (8, 5)), "sudo pacman -S xdebug");
        assert_eq!(linux_package("ID=ubuntu\nID_LIKE=debian\n", (8, 3)), "sudo apt install php8.3-xdebug");
        assert_eq!(linux_package("ID=\"fedora\"\n", (8, 3)), "sudo dnf install php-pecl-xdebug3");
        assert!(dockerfile(&recommended("8.5.1").unwrap(), true).contains("pecl install xdebug-3.5.3"));
        assert!(ini("172.30.53.1", 9003).contains("xdebug.client_host=172.30.53.1"));
    }
}
