#![allow(dead_code)] // chaque fichier de test n'utilise qu'une partie des outils

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::{Client, Method, RequestBuilder, Response, StatusCode};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use savesync_core::api::{
    CreateSnapshotRequest, MissingBlobsRequest, MissingBlobsResponse, PairConfirmRequest, PairRequest, PairResponse,
    PairStatus, PairingRequestList, Platform,
};
use savesync_core::pairing::{CertFingerprint, PairingNonce, VerificationCode};
use savesync_core::snapshot::{Entry, SnapshotReason};
use savesync_core::{LogicalPath, Sha256, SnapshotId, UnixMillis};
use savesync_server::{Config, RunningServer};
use tempfile::TempDir;

pub const ADMIN_KEY: &str = "test-admin-key-0123456789";

#[derive(Debug)]
pub struct Pinned {
    provider: Arc<CryptoProvider>,
    expected: Option<CertFingerprint>,
    pub seen: Arc<Mutex<Option<CertFingerprint>>>,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let fingerprint = CertFingerprint::from_der(end_entity);
        *self.seen.lock().unwrap() = Some(fingerprint);
        match self.expected {
            Some(expected) if expected != fingerprint => {
                Err(rustls::Error::General("empreinte du certificat inattendue".into()))
            }
            _ => Ok(ServerCertVerified::assertion()),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

pub fn tls_config(
    expected: Option<CertFingerprint>,
    alpn: &[&[u8]],
) -> (rustls::ClientConfig, Arc<Mutex<Option<CertFingerprint>>>) {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let seen = Arc::new(Mutex::new(None));
    let verifier = Pinned {
        provider: Arc::clone(&provider),
        expected,
        seen: Arc::clone(&seen),
    };
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    config.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    (config, seen)
}

pub fn client(expected: Option<CertFingerprint>) -> (Client, Arc<Mutex<Option<CertFingerprint>>>) {
    let (config, seen) = tls_config(expected, &[b"h2", b"http/1.1"]);
    let client = Client::builder()
        .tls_backend_preconfigured(config)
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap();
    (client, seen)
}

pub struct TestServer {
    pub dir: TempDir,
    pub server: Option<RunningServer>,
    pub base: String,
    pub client: Client,
}

impl TestServer {
    pub async fn start() -> Self {
        Self::start_with(|_| {}).await
    }

    pub async fn start_with(tweak: impl FnOnce(&mut Config)) -> Self {
        Self::start_in(tempfile::tempdir().unwrap(), tweak).await
    }

    pub async fn start_in(dir: TempDir, tweak: impl FnOnce(&mut Config)) -> Self {
        let mut config = Config::for_tests(dir.path().join("data"));
        tweak(&mut config);
        let server = savesync_server::start(config).await.expect("démarrage du serveur");
        let base = format!("https://127.0.0.1:{}", server.local_addr.port());
        let (client, _) = client(Some(server.info.tls_fingerprint));
        Self {
            dir,
            server: Some(server),
            base,
            client,
        }
    }

    pub fn data(&self) -> PathBuf {
        self.dir.path().join("data")
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    pub fn fingerprint(&self) -> CertFingerprint {
        self.server.as_ref().unwrap().info.tls_fingerprint
    }

    pub fn admin(&self, method: Method, path: &str) -> RequestBuilder {
        self.client.request(method, self.url(path)).bearer_auth(ADMIN_KEY)
    }

    pub fn device(&self, token: &str, method: Method, path: &str) -> RequestBuilder {
        self.client.request(method, self.url(path)).bearer_auth(token)
    }

    pub async fn pair(&self, name: &str) -> String {
        let nonce = PairingNonce::generate().unwrap();
        let response: PairResponse = self
            .client
            .post(self.url("/api/v1/pair"))
            .json(&PairRequest {
                device_name: name.into(),
                platform: Platform::Linux,
                app_version: "0.1.0".into(),
                nonce_commitment: nonce.commitment(),
            })
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let id = response.request_id;
        let status: PairStatus = self
            .client
            .post(self.url(&format!("/api/v1/pair/{id}/confirm")))
            .json(&PairConfirmRequest { client_nonce: nonce })
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(matches!(status, PairStatus::Pending { .. }), "{status:?}");
        let code = VerificationCode::derive(&self.fingerprint(), &nonce, &response.server_nonce);
        let list: PairingRequestList = self
            .admin(Method::GET, "/api/v1/pairing-requests")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let request = list.requests.iter().find(|r| r.id == id).expect("demande visible");
        assert_eq!(request.verification_code, code);
        let approved = self
            .admin(Method::POST, &format!("/api/v1/pairing-requests/{id}/approve"))
            .send()
            .await
            .unwrap();
        assert_eq!(approved.status(), StatusCode::NO_CONTENT);
        let status: PairStatus = self
            .client
            .get(self.url(&format!("/api/v1/pair/{id}")))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        match status {
            PairStatus::Approved { token, .. } => token.expose_secret().to_owned(),
            other => panic!("appairage non approuvé : {other:?}"),
        }
    }

    pub async fn upload(&self, token: &str, contents: &[&[u8]]) {
        let hashes: Vec<Sha256> = contents.iter().map(Sha256::digest).collect();
        let missing: MissingBlobsResponse = self
            .device(token, Method::POST, "/api/v1/blobs/missing")
            .json(&MissingBlobsRequest { blobs: hashes.clone() })
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        for (hash, content) in hashes.iter().zip(contents) {
            if missing.missing.contains(hash) {
                let response = self
                    .device(token, Method::PUT, &format!("/api/v1/blobs/{hash}"))
                    .body(content.to_vec())
                    .send()
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::CREATED);
            }
        }
    }

    pub async fn commit(
        &self,
        token: &str,
        key: &str,
        parent: Option<SnapshotId>,
        reason: SnapshotReason,
        entries: Vec<Entry>,
    ) -> Response {
        self.device(token, Method::POST, &format!("/api/v1/games/{key}/snapshots"))
            .json(&CreateSnapshotRequest {
                parent,
                reason,
                captured_at_ms: UnixMillis::now(),
                game_name: Some("Celeste".into()),
                entries,
            })
            .send()
            .await
            .unwrap()
    }

    pub fn tmp_files(&self) -> usize {
        count_files(&self.data().join("tmp"))
    }

    pub async fn stop(mut self) -> TempDir {
        if let Some(server) = self.server.take() {
            server.shutdown().await.unwrap();
        }
        self.dir
    }
}

pub fn count_files(dir: &Path) -> usize {
    std::fs::read_dir(dir).map(|d| d.count()).unwrap_or(0)
}

pub fn entry(path: &str, content: &[u8]) -> Entry {
    Entry {
        path: LogicalPath::parse(path).unwrap(),
        sha256: Sha256::digest(content),
        size: content.len() as u64,
        mtime_ms: UnixMillis(1_764_424_800_000),
    }
}
