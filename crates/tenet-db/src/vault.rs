//! Passwords sealed with AES-256-GCM under a master key kept in the session keyring (GNOME
//! Keyring, KWallet… through the Secret Service under Linux; the login Keychain under macOS;
//! the Credential Manager under Windows). The keyring opens with the session, so a logged-in
//! user never types a password; the JSON alone reveals nothing.
//!
//! Also reads the credentials IntelliJ left in the same keyring, for the import.

use std::collections::HashMap;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
#[cfg(not(any(windows, target_os = "macos")))]
use secret_service::{EncryptionType, SecretService};

use crate::config::{Sealed, getrandom};

const PREFIX: &str = "enc:v1:";
#[cfg(not(any(windows, target_os = "macos")))]
const ATTRIBUTES: [(&str, &str); 2] = [("application", "tenet"), ("purpose", "master-key")];
/// La clé de l'ancien outil autonome : reprise telle quelle, sinon ses mots de passe seraient perdus.
#[cfg(not(any(windows, target_os = "macos")))]
const LEGACY: [(&str, &str); 2] = [("application", crate::config::LEGACY_NAME), ("purpose", "master-key")];

#[derive(Clone)]
pub struct Vault {
    cipher: Aes256Gcm,
}

impl std::fmt::Debug for Vault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Vault")
    }
}

fn err(e: impl std::fmt::Display) -> String {
    format!("trousseau : {e}")
}

impl Vault {
    pub fn from_key(key: &[u8; 32]) -> Self {
        Self { cipher: Aes256Gcm::new_from_slice(key).expect("32-byte key") }
    }

    /// The master key from the Keychain (macOS) or the Credential Manager (Windows), created on
    /// first use.
    #[cfg(any(windows, target_os = "macos"))]
    pub async fn open() -> Result<Self, String> {
        let key = tokio::task::spawn_blocking(|| -> Result<[u8; 32], String> {
            let entry = keyring::Entry::new("tenet", "master-key").map_err(err)?;
            match entry.get_password() {
                Ok(secret) => {
                    let bytes = B64.decode(secret.trim()).map_err(|_| err("clé maître illisible"))?;
                    bytes.try_into().map_err(|_| err("clé maître de mauvaise taille"))
                }
                Err(keyring::Error::NoEntry) => {
                    let mut key = [0u8; 32];
                    getrandom(&mut key);
                    entry.set_password(&B64.encode(key)).map_err(err)?;
                    Ok(key)
                }
                Err(e) => Err(err(e)),
            }
        })
        .await
        .map_err(err)??;
        Ok(Self::from_key(&key))
    }

    /// The master key from the keyring, created on first use.
    #[cfg(not(any(windows, target_os = "macos")))]
    pub async fn open() -> Result<Self, String> {
        let ss = SecretService::connect(EncryptionType::Dh).await.map_err(err)?;
        let collection = ss.get_default_collection().await.map_err(err)?;
        collection.ensure_unlocked().await.map_err(err)?;
        let found = collection.search_items(HashMap::from(ATTRIBUTES)).await.map_err(err)?;
        if let Some(item) = found.first() {
            item.ensure_unlocked().await.map_err(err)?;
            let secret = item.get_secret().await.map_err(err)?;
            let bytes = B64.decode(&secret).map_err(|_| err("clé maître illisible"))?;
            let key: [u8; 32] = bytes.try_into().map_err(|_| err("clé maître de mauvaise taille"))?;
            return Ok(Self::from_key(&key));
        }
        // Pas encore de clé à notre nom : celle de l'ancien outil, si elle existe, est recopiée.
        let legacy = collection.search_items(HashMap::from(LEGACY)).await.map_err(err)?;
        let mut key = [0u8; 32];
        if let Some(item) = legacy.first() {
            item.ensure_unlocked().await.map_err(err)?;
            let secret = item.get_secret().await.map_err(err)?;
            let bytes = B64.decode(&secret).map_err(|_| err("clé maître illisible"))?;
            key = bytes.try_into().map_err(|_| err("clé maître de mauvaise taille"))?;
        } else {
            getrandom(&mut key);
        }
        collection
            .create_item("Tenet — clé de chiffrement des mots de passe", HashMap::from(ATTRIBUTES), B64.encode(key).as_bytes(), true, "text/plain")
            .await
            .map_err(err)?;
        Ok(Self::from_key(&key))
    }

    pub fn seal(&self, plain: &str) -> Sealed {
        let mut nonce = [0u8; 12];
        getrandom(&mut nonce);
        let ct = self.cipher.encrypt(&Nonce::from(nonce), plain.as_bytes()).expect("AES-GCM encrypt");
        let mut blob = Vec::with_capacity(12 + ct.len());
        blob.extend_from_slice(&nonce);
        blob.extend_from_slice(&ct);
        Sealed(format!("{PREFIX}{}", B64.encode(blob)))
    }

    pub fn unseal(&self, sealed: &Sealed) -> Result<String, String> {
        let body = sealed.0.strip_prefix(PREFIX).ok_or("mot de passe dans un format inconnu")?;
        let blob = B64.decode(body).map_err(|_| "mot de passe illisible")?;
        if blob.len() < 12 + 16 {
            return Err("mot de passe tronqué".into());
        }
        let nonce: [u8; 12] = blob[..12].try_into().unwrap();
        let plain = self.cipher.decrypt(&Nonce::from(nonce), &blob[12..]).map_err(|_| "mot de passe enregistré illisible : la clé du trousseau a changé")?;
        String::from_utf8(plain).map_err(|_| "mot de passe non UTF-8".into())
    }
}

/// IntelliJ's credentials in the macOS Keychain: a generic password per service, the user as
/// its account. Read with `security`, which finds an item by service alone.
#[cfg(target_os = "macos")]
pub async fn intellij_credentials(services: &[String]) -> Result<HashMap<String, (String, String)>, String> {
    let services = services.to_vec();
    tokio::task::spawn_blocking(move || {
        let mut out = HashMap::new();
        for service in services {
            let run = |extra: &[&str]| std::process::Command::new("security").args(["find-generic-password", "-s", &service]).args(extra).output().ok().filter(|o| o.status.success());
            let Some(pw) = run(&["-w"]) else { continue };
            let secret = String::from_utf8_lossy(&pw.stdout).trim_end_matches('\n').to_string();
            // `"acct"<blob>="fabio"` among the attributes.
            let account = run(&[]).and_then(|o| {
                let text = String::from_utf8_lossy(&o.stdout).into_owned();
                text.lines().find_map(|l| l.trim().strip_prefix("\"acct\"<blob>=\"").and_then(|r| r.strip_suffix('"')).map(String::from))
            });
            let pair = match account.filter(|a| !a.is_empty()) {
                Some(user) => (user, secret),
                None => split_intellij(&secret),
            };
            out.insert(service, pair);
        }
        out
    })
    .await
    .map_err(err)
}

/// IntelliJ's credentials in the Windows Credential Manager (when IntelliJ was set to keep its
/// passwords there rather than in its KeePass file): one generic credential per service.
#[cfg(windows)]
pub async fn intellij_credentials(services: &[String]) -> Result<HashMap<String, (String, String)>, String> {
    let services = services.to_vec();
    tokio::task::spawn_blocking(move || {
        let mut out = HashMap::new();
        for service in services {
            let Ok(entry) = keyring::Entry::new_with_target(&service, &service, "") else { continue };
            if let Ok(secret) = entry.get_password() {
                out.insert(service, split_intellij(&secret));
            }
        }
        out
    })
    .await
    .map_err(err)
}

/// IntelliJ's credential for `service` ("IntelliJ Platform DB — <uuid>"…): (user, password).
/// IntelliJ stores `user@password`, with `\` escaping an `@` or `\` in the user.
#[cfg(not(any(windows, target_os = "macos")))]
pub async fn intellij_credentials(services: &[String]) -> Result<HashMap<String, (String, String)>, String> {
    let ss = SecretService::connect(EncryptionType::Dh).await.map_err(err)?;
    let mut out = HashMap::new();
    for service in services {
        let found = ss.search_items(HashMap::from([("service", service.as_str())])).await.map_err(err)?;
        let item = match (found.unlocked.first(), found.locked.first()) {
            (Some(i), _) => i,
            (None, Some(i)) => {
                i.unlock().await.map_err(err)?;
                i
            }
            _ => continue,
        };
        let secret = item.get_secret().await.map_err(err)?;
        let text = String::from_utf8_lossy(&secret).into_owned();
        out.insert(service.clone(), split_intellij(&text));
    }
    Ok(out)
}

fn split_intellij(s: &str) -> (String, String) {
    let mut user = String::new();
    let mut chars = s.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' => {
                if let Some((_, n)) = chars.next() {
                    user.push(n);
                }
            }
            '@' => return (user, s[i + 1..].to_string()),
            _ => user.push(c),
        }
    }
    // No `@`: a bare password.
    (String::new(), s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_round_trip() {
        let v = Vault::from_key(&[7u8; 32]);
        let s = v.seal("p@ss wörd");
        assert!(s.0.starts_with(PREFIX));
        assert_ne!(v.seal("p@ss wörd"), s, "fresh nonce each time");
        assert_eq!(v.unseal(&s).unwrap(), "p@ss wörd");
        let other = Vault::from_key(&[8u8; 32]);
        assert!(other.unseal(&s).is_err());
    }

    #[test]
    fn intellij_format() {
        assert_eq!(split_intellij("fabio@se@cret"), ("fabio".into(), "se@cret".into()));
        assert_eq!(split_intellij("@pw"), ("".into(), "pw".into()));
        assert_eq!(split_intellij("a\\@b@pw"), ("a@b".into(), "pw".into()));
    }
}
