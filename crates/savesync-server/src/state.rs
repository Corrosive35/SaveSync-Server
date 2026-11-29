use std::sync::Arc;
use std::time::Duration;

use savesync_core::api::ServerInfo;
use savesync_core::ids::ServerId;
use savesync_core::pairing::CertFingerprint;
use savesync_core::snapshot::MANIFEST_FORMAT_VERSION;
use tokio::sync::RwLock;

use crate::blobs::BlobStore;
use crate::config::Config;
use crate::db::Db;
use crate::error::{ApiError, ApiResult};
use crate::ratelimit::RateLimiter;

#[derive(Clone)]
pub struct AppState {
    inner: Arc<Inner>,
}

pub struct Inner {
    pub config: Config,
    pub db: Db,
    pub blobs: BlobStore,
    pub server_id: ServerId,
    pub fingerprint: CertFingerprint,
    /// Partagé par les écritures de blobs, exclusif pour le ménage : un blob redevenu utile n'est pas supprimé.
    pub blob_gate: RwLock<()>,
    pub pair_limiter: RateLimiter,
    pub login_limiter: RateLimiter,
}

impl AppState {
    pub fn new(config: Config, db: Db, blobs: BlobStore, server_id: ServerId, fingerprint: CertFingerprint) -> Self {
        Self {
            inner: Arc::new(Inner {
                config,
                db,
                blobs,
                server_id,
                fingerprint,
                blob_gate: RwLock::new(()),
                pair_limiter: RateLimiter::new(10, Duration::from_secs(600)),
                login_limiter: RateLimiter::new(10, Duration::from_secs(300)),
            }),
        }
    }

    pub fn server_info(&self) -> ServerInfo {
        ServerInfo {
            server_id: self.server_id,
            name: self.config.server_name.clone(),
            server_version: env!("CARGO_PKG_VERSION").to_owned(),
            api_version: savesync_core::api::API_VERSION,
            manifest_format_version: MANIFEST_FORMAT_VERSION,
            tls_fingerprint: self.fingerprint,
        }
    }

    pub fn ensure_space(&self, needed: u64) -> ApiResult<()> {
        let available = match fs4::available_space(&self.config.data_dir) {
            Ok(available) => available,
            Err(e) => {
                tracing::warn!("espace libre illisible ({e}) : envoi accepté");
                return Ok(());
            }
        };
        if available < needed.saturating_add(self.config.min_free_bytes) {
            tracing::warn!(
                "espace insuffisant : {available} octets libres, {needed} demandés, réserve {}",
                self.config.min_free_bytes
            );
            return Err(ApiError::insufficient_storage("plus assez d'espace sur le serveur"));
        }
        Ok(())
    }
}

impl std::ops::Deref for AppState {
    type Target = Inner;

    fn deref(&self) -> &Inner {
        &self.inner
    }
}
