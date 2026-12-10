//! SSH tunnels in-process (russh): a local port on 127.0.0.1 whose connections are forwarded,
//! each in its own `direct-tcpip` channel, to the database host as the SSH server sees it.
//! The server key is checked against ~/.ssh/known_hosts; an unknown host is learnt, as
//! `ssh -o StrictHostKeyChecking=accept-new` does; a changed key is refused.

use std::sync::Arc;
use std::time::Duration;

use russh::client::{self, Handle};
use russh::keys::known_hosts::learn_known_hosts;
use russh::keys::{PrivateKeyWithHashAlg, PublicKeyOrCertificate, check_known_hosts, load_secret_key};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::config::{Ssh, SshAuth};

pub struct Client {
    host: String,
    port: u16,
}

impl client::Handler for Client {
    type Error = russh::Error;

    async fn check_server_key(&mut self, server: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = server else {
            // Host certificates are not handled: refused rather than trusted blindly.
            return Ok(false);
        };
        match check_known_hosts(&self.host, self.port, key) {
            Ok(true) => Ok(true),
            Ok(false) => {
                // Unknown: learnt for next time.
                let _ = learn_known_hosts(&self.host, self.port, key);
                Ok(true)
            }
            // The key changed: refused.
            Err(_) => Ok(false),
        }
    }
}

/// Secrets for the tunnel, unsealed by the caller.
#[derive(Clone, Default)]
pub struct SshSecrets {
    pub password: Option<String>,
    pub passphrase: Option<String>,
}

pub struct Tunnel {
    pub local_port: u16,
    accept: JoinHandle<()>,
    _session: Arc<Handle<Client>>,
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

fn expand(path: &str) -> String {
    match path.strip_prefix("~/") {
        Some(rest) => crate::config::home_dir().join(rest).to_string_lossy().into_owned(),
        None => path.to_string(),
    }
}

async fn authenticate(session: &mut Handle<Client>, ssh: &Ssh, secrets: &SshSecrets) -> Result<(), String> {
    let user = ssh.user.clone();
    let ok = match &ssh.auth {
        SshAuth::Password { .. } => {
            let pw = secrets.password.clone().ok_or("mot de passe SSH manquant")?;
            session.authenticate_password(user, pw).await.map_err(|e| e.to_string())?.success()
        }
        SshAuth::Key { path, .. } => {
            let key = load_secret_key(expand(path), secrets.passphrase.as_deref()).map_err(|e| format!("clé SSH {path} : {e}"))?;
            let hash = session.best_supported_rsa_hash().await.map_err(|e| e.to_string())?.flatten();
            session.authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), hash)).await.map_err(|e| e.to_string())?.success()
        }
        SshAuth::Agent => {
            use russh::keys::agent::client::AgentClient;
            // Unix : $SSH_AUTH_SOCK. Windows : l'agent d'OpenSSH (tube nommé), sinon Pageant.
            #[cfg(unix)]
            let agent = AgentClient::connect_env().await.map_err(|e| format!("agent SSH : {e}"))?;
            #[cfg(windows)]
            let agent = match AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent").await {
                Ok(a) => a.dynamic(),
                Err(_) => AgentClient::connect_pageant().await.map_err(|e| format!("agent SSH : {e}"))?.dynamic(),
            };
            with_agent(session, user, agent).await?
        }
    };
    if ok { Ok(()) } else { Err(format!("SSH {}@{} : authentification refusée", ssh.user, ssh.host)) }
}

/// Essaie chaque clé de l'agent.
async fn with_agent<S>(session: &mut Handle<Client>, user: String, mut agent: russh::keys::agent::client::AgentClient<S>) -> Result<bool, String>
where
    S: russh::keys::agent::client::AgentStream + Send + Unpin + 'static,
{
    let ids = agent.request_identities().await.map_err(|e| format!("agent SSH : {e}"))?;
    let hash = session.best_supported_rsa_hash().await.map_err(|e| e.to_string())?.flatten();
    for id in ids {
        if let russh::keys::agent::AgentIdentity::PublicKey { key, .. } = id
            && session.authenticate_publickey_with(user.clone(), key, hash, &mut agent).await.map_err(|e| e.to_string())?.success()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// An authenticated SSH session.
pub async fn connect(ssh: &Ssh, secrets: &SshSecrets) -> Result<Handle<Client>, String> {
    let config = Arc::new(client::Config {
        nodelay: true,
        keepalive_interval: Some(Duration::from_secs(30)),
        keepalive_max: 4,
        // Large windows: a dump streams hundreds of MB through one channel.
        window_size: 64 * 1024 * 1024,
        maximum_packet_size: 65_535,
        channel_buffer_size: 1024,
        ..Default::default()
    });
    let handler = Client { host: ssh.host.clone(), port: ssh.port };
    let connect = client::connect(config, (ssh.host.as_str(), ssh.port), handler);
    let mut session = tokio::time::timeout(Duration::from_secs(15), connect)
        .await
        .map_err(|_| format!("SSH {} : délai dépassé", ssh.host))?
        .map_err(|e| match e {
            russh::Error::UnknownKey => format!("SSH {} : la clé du serveur a changé (voir ~/.ssh/known_hosts)", ssh.host),
            e => format!("SSH {} : {e}", ssh.host),
        })?;
    authenticate(&mut session, ssh, secrets).await?;
    Ok(session)
}

/// Opens the SSH session and the local port forwarding to `target_host:target_port`.
pub async fn open(ssh: &Ssh, secrets: &SshSecrets, target_host: &str, target_port: u16) -> Result<Tunnel, String> {
    let session = connect(ssh, secrets).await?;
    let session = Arc::new(session);
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(|e| e.to_string())?;
    let local_port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let target_host = target_host.to_string();
    let s = session.clone();
    let accept = tokio::spawn(async move {
        while let Ok((mut socket, peer)) = listener.accept().await {
            let _ = socket.set_nodelay(true);
            let s = s.clone();
            let host = target_host.clone();
            tokio::spawn(async move {
                let Ok(channel) = s.channel_open_direct_tcpip(host, target_port as u32, peer.ip().to_string(), peer.port() as u32).await else {
                    return;
                };
                let mut stream = channel.into_stream();
                let _ = tokio::io::copy_bidirectional_with_sizes(&mut socket, &mut stream, 256 * 1024, 256 * 1024).await;
            });
        }
    });
    Ok(Tunnel { local_port, accept, _session: session })
}
