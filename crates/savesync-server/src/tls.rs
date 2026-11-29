use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::connect_info::Connected;
use axum::serve::{IncomingStream, Listener};
use rustls::ServerConfig;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use savesync_core::pairing::CertFingerprint;
use thiserror::Error;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

use crate::blobs::write_file_atomic;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug)]
pub struct Identity {
    pub chain: Vec<CertificateDer<'static>>,
    pub key: PrivateKeyDer<'static>,
    pub fingerprint: CertFingerprint,
    pub generated: bool,
}

#[derive(Debug, Error)]
pub enum TlsError {
    #[error("{path} : {message}")]
    File { path: PathBuf, message: String },
    #[error("création du certificat : {0}")]
    Generate(#[from] rcgen::Error),
    #[error("configuration TLS : {0}")]
    Rustls(#[from] rustls::Error),
    #[error("certificat : {0}")]
    Io(#[from] io::Error),
}

pub fn load_or_create(
    tls_dir: &Path,
    provided: Option<(&Path, &Path)>,
    server_name: &str,
    server_id: &str,
) -> Result<Identity, TlsError> {
    if let Some((cert, key)) = provided {
        return load(cert, key, false);
    }
    let cert_path = tls_dir.join("cert.pem");
    let key_path = tls_dir.join("key.pem");
    if cert_path.is_file() && key_path.is_file() {
        return load(&cert_path, &key_path, false);
    }
    if cert_path.exists() || key_path.exists() {
        tracing::warn!(
            "certificat incomplet dans {} : un nouveau est créé, les appareils devront être reliés à nouveau",
            tls_dir.display()
        );
    }
    let (cert_pem, key_pem) = generate(server_name, server_id)?;
    write_file_atomic(&key_path, key_pem.as_bytes())?;
    write_file_atomic(&cert_path, cert_pem.as_bytes())?;
    let mut identity = load(&cert_path, &key_path, true)?;
    identity.generated = true;
    Ok(identity)
}

/// Numéro de série dérivé de la clé : jamais deux fois le même (Firefox le refuse).
pub fn generate(server_name: &str, server_id: &str) -> Result<(String, String), rcgen::Error> {
    let key_pair = rcgen::KeyPair::generate()?;
    let mut names = vec!["localhost".to_owned(), "savesync.local".to_owned()];
    let host = sanitize_dns_label(server_name);
    if !host.is_empty() {
        names.push(host.clone());
        names.push(format!("{host}.local"));
    }
    let mut params = rcgen::CertificateParams::new(names)?;
    params.distinguished_name = rcgen::DistinguishedName::new();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, format!("SaveSync {server_name}"));
    params
        .distinguished_name
        .push(rcgen::DnType::OrganizationalUnitName, server_id.to_owned());
    let cert = params.self_signed(&key_pair)?;
    Ok((cert.pem(), key_pair.serialize_pem()))
}

pub fn sanitize_dns_label(name: &str) -> String {
    let label: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let label = label.trim_matches('-');
    label.chars().take(63).collect()
}

fn load(cert_path: &Path, key_path: &Path, generated: bool) -> Result<Identity, TlsError> {
    let file_error = |path: &Path, message: String| TlsError::File {
        path: path.to_owned(),
        message,
    };
    let chain: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(cert_path)
        .map_err(|e| file_error(cert_path, e.to_string()))?
        .collect::<Result<_, _>>()
        .map_err(|e| file_error(cert_path, e.to_string()))?;
    let leaf = chain
        .first()
        .ok_or_else(|| file_error(cert_path, "aucun certificat".into()))?;
    let fingerprint = CertFingerprint::from_der(leaf);
    let key = PrivateKeyDer::from_pem_file(key_path).map_err(|e| file_error(key_path, e.to_string()))?;
    Ok(Identity {
        chain,
        key,
        fingerprint,
        generated,
    })
}

pub fn server_config(identity: &Identity) -> Result<Arc<ServerConfig>, TlsError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(identity.chain.clone(), identity.key.clone_key())?;
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientAddr(pub SocketAddr);

/// Poignées de main dans des tâches séparées : un client lent ne bloque pas les autres.
pub struct TlsListener {
    incoming: mpsc::Receiver<(TlsStream<TcpStream>, SocketAddr)>,
    local_addr: SocketAddr,
}

impl TlsListener {
    pub fn new(tcp: TcpListener, config: Arc<ServerConfig>) -> io::Result<Self> {
        let local_addr = tcp.local_addr()?;
        let acceptor = TlsAcceptor::from(config);
        let (sender, incoming) = mpsc::channel(64);
        tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    () = sender.closed() => break,
                    accepted = tcp.accept() => accepted,
                };
                match accepted {
                    Ok((stream, peer)) => {
                        let _ = stream.set_nodelay(true);
                        let acceptor = acceptor.clone();
                        let sender = sender.clone();
                        tokio::spawn(async move {
                            match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
                                Ok(Ok(tls)) => {
                                    let _ = sender.send((tls, peer)).await;
                                }
                                Ok(Err(e)) => tracing::debug!("poignée de main TLS refusée ({peer}) : {e}"),
                                Err(_) => tracing::debug!("poignée de main TLS trop lente ({peer})"),
                            }
                        });
                    }
                    Err(e) => {
                        tracing::warn!("connexion refusée : {e}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            }
        });
        Ok(Self { incoming, local_addr })
    }
}

impl Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.incoming.recv().await {
            Some(connection) => connection,
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        Ok(self.local_addr)
    }
}

impl Connected<IncomingStream<'_, TlsListener>> for ClientAddr {
    fn connect_info(stream: IncomingStream<'_, TlsListener>) -> Self {
        Self(*stream.remote_addr())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_once_then_reuses() {
        let dir = tempfile::tempdir().unwrap();
        let first = load_or_create(dir.path(), None, "Tower", "id").unwrap();
        assert!(first.generated);
        let again = load_or_create(dir.path(), None, "Tower", "id").unwrap();
        assert!(!again.generated);
        assert_eq!(first.fingerprint, again.fingerprint);
        assert_eq!(again.fingerprint, CertFingerprint::from_der(&again.chain[0]));
        server_config(&again).unwrap();

        let other = tempfile::tempdir().unwrap();
        let different = load_or_create(other.path(), None, "Tower", "id").unwrap();
        assert_ne!(first.fingerprint, different.fingerprint);
    }

    #[test]
    fn dns_labels() {
        assert_eq!(sanitize_dns_label("Tower"), "tower");
        assert_eq!(sanitize_dns_label(" Mon NAS!"), "mon-nas");
        assert_eq!(sanitize_dns_label("…"), "");
    }
}
