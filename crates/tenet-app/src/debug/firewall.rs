//! Le pare-feu du poste, qui peut empêcher Xdebug (dans un conteneur ou ailleurs) de joindre
//! Tenet : lequel est actif, et la commande qui ouvre le port. Tenet ne l'exécute que sur un
//! clic, élevée par pkexec (la fenêtre de polkit demande le mot de passe).

use crate::i18n::t;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Ufw,
    Firewalld,
    Nft,
    Iptables,
    /// Aucun pare-feu reconnu (Linux).
    Unknown,
    Mac,
    Windows,
}

/// Comment ouvrir le port.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub kind: Kind,
    /// La commande à montrer (et à copier).
    pub display: String,
    /// Ce qui s'exécute en root (pkexec) ; None : à faire soi-même.
    pub argv: Option<Vec<String>>,
}

fn active(unit: &str) -> bool {
    crate::platform::command("systemctl").args(["is-active", unit]).stdin(std::process::Stdio::null()).output().is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "active")
}

/// Le pare-feu en place. `ufw status` demande root : on se fie à systemd, puis aux binaires.
pub fn detect() -> Kind {
    if cfg!(target_os = "macos") {
        return Kind::Mac;
    }
    if cfg!(windows) {
        return Kind::Windows;
    }
    let has = |b: &str| crate::platform::which(b).is_some() || std::path::Path::new("/usr/sbin").join(b).exists();
    if active("firewalld") {
        Kind::Firewalld
    } else if active("ufw") || has("ufw") {
        Kind::Ufw
    } else if has("firewall-cmd") {
        Kind::Firewalld
    } else if active("nftables") || has("nft") {
        Kind::Nft
    } else if has("iptables") {
        Kind::Iptables
    } else {
        Kind::Unknown
    }
}

/// La commande qui laisse `subnet` joindre le port TCP du poste.
pub fn plan(kind: Kind, subnet: &str, port: u16) -> Plan {
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let p = port.to_string();
    match kind {
        Kind::Ufw => {
            let argv = s(&["ufw", "allow", "from", subnet, "to", "any", "port", &p, "proto", "tcp"]);
            Plan { kind, display: argv.join(" "), argv: Some(argv) }
        }
        Kind::Firewalld => {
            let rule = format!("rule family=ipv4 source address={subnet} port port={port} protocol=tcp accept");
            let line = format!("firewall-cmd --permanent --add-rich-rule='{rule}' && firewall-cmd --reload");
            Plan { kind, display: line.clone(), argv: Some(s(&["sh", "-c", &line])) }
        }
        Kind::Nft => Plan { kind, display: format!("nft insert rule inet filter input ip saddr {subnet} tcp dport {port} accept"), argv: None },
        Kind::Iptables | Kind::Unknown => Plan { kind, display: format!("iptables -I INPUT -s {subnet} -p tcp --dport {port} -j ACCEPT"), argv: None },
        Kind::Mac => Plan { kind, display: t("Réglages Système › Réseau › Coupe-feu › Options : autoriser les connexions entrantes pour Tenet.").into(), argv: None },
        Kind::Windows => {
            let rule = format!("advfirewall firewall add rule name=\"Tenet Xdebug {port}\" dir=in action=allow protocol=TCP localport={port} remoteip={subnet}");
            let ps = format!("Start-Process netsh -Verb RunAs -ArgumentList '{}'", rule.replace('\'', "''"));
            Plan { kind, display: format!("netsh {rule}"), argv: Some(s(&["powershell", "-NoProfile", "-Command", &ps])) }
        }
    }
}

/// La commande élevée à lancer sur le clic : pkexec sous Linux, PowerShell (RunAs) sous
/// Windows. None : pas d'élévation graphique (le terminal avec sudo, ou rien).
pub fn elevated(plan: &Plan, has_pkexec: bool) -> Option<Vec<String>> {
    let argv = plan.argv.clone()?;
    match plan.kind {
        Kind::Windows => Some(argv),
        _ if has_pkexec => Some(std::iter::once("pkexec".to_string()).chain(argv).collect()),
        _ => None,
    }
}

/// La ligne pour le terminal intégré, quand pkexec manque.
pub fn sudo_line(plan: &Plan) -> Option<String> {
    match plan.kind {
        Kind::Mac | Kind::Windows => None,
        Kind::Firewalld => Some(format!("sudo sh -c \"{}\"", plan.display)),
        _ => Some(format!("sudo {}", plan.display)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_firewall_command_by_case() {
        let p = plan(Kind::Ufw, "172.30.53.0/24", 9003);
        assert_eq!(p.display, "ufw allow from 172.30.53.0/24 to any port 9003 proto tcp");
        assert_eq!(elevated(&p, true).unwrap()[..3], ["pkexec", "ufw", "allow"]);
        assert_eq!(elevated(&p, false), None);
        assert_eq!(sudo_line(&p).unwrap(), "sudo ufw allow from 172.30.53.0/24 to any port 9003 proto tcp");
        let p = plan(Kind::Firewalld, "10.0.0.0/8", 9003);
        assert!(p.display.starts_with("firewall-cmd --permanent --add-rich-rule='rule family=ipv4 source address=10.0.0.0/8 port port=9003"));
        assert!(p.display.ends_with("&& firewall-cmd --reload"));
        assert_eq!(elevated(&p, true).unwrap()[..3], ["pkexec", "sh", "-c"]);
        let p = plan(Kind::Nft, "10.0.0.0/8", 9003);
        assert_eq!(p.argv, None);
        assert_eq!(elevated(&p, true), None);
        assert!(plan(Kind::Iptables, "10.0.0.0/8", 9003).display.starts_with("iptables -I INPUT -s 10.0.0.0/8"));
        let p = plan(Kind::Windows, "172.17.0.0/16", 9003);
        assert!(p.display.starts_with("netsh advfirewall firewall add rule"));
        assert_eq!(elevated(&p, false).unwrap()[0], "powershell");
        assert_eq!(sudo_line(&p), None);
    }
}
