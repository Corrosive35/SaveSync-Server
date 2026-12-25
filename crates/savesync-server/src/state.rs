use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use savesync_core::api::{ServerFeature, ServerInfo};
use savesync_core::ids::ServerId;
use savesync_core::pairing::CertFingerprint;
use savesync_core::snapshot::MANIFEST_FORMAT_VERSION;
use tokio::sync::RwLock;

use crate::blobs::BlobStore;
use crate::config::Config;
use crate::db::Db;
use crate::error::{ApiError, ApiResult};
use crate::events::EventHub;
use crate::integrity::Integrity;
use crate::notify::{self, Notifier};
use crate::ratelimit::RateLimiter;
use crate::uploads::Uploads;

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
    pub invite_limiter: RateLimiter,
    pub events: EventHub,
    pub notifier: Notifier,
    pub integrity: Integrity,
    pub counters: Counters,
    pub uploads: Uploads,
    pub started_at_ms: i64,
}

#[derive(Debug, Default)]
pub struct Counters {
    pub blobs_received: AtomicU64,
    pub bytes_received: AtomicU64,
    pub snapshots_created: AtomicU64,
    pub conflicts: AtomicU64,
    pub uploads_opened: AtomicU64,
}

impl Counters {
    pub fn add(counter: &AtomicU64, n: u64) {
        counter.fetch_add(n, Ordering::Relaxed);
    }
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
                invite_limiter: RateLimiter::new(20, Duration::from_secs(600)),
                events: EventHub::new(),
                notifier: Notifier::default(),
                integrity: Integrity::default(),
                counters: Counters::default(),
                uploads: Uploads::default(),
                started_at_ms: savesync_core::time::UnixMillis::now().0,
            }),
        }
    }

    pub fn server_info(&self) -> ServerInfo {
        let mut features = vec![
            ServerFeature::WinRegistry,
            ServerFeature::Invitations,
            ServerFeature::SaveLocations,
        ];
        if self.config.resumable_uploads {
            features.push(ServerFeature::ResumableUploads);
        }
        ServerInfo {
            server_id: self.server_id,
            name: self.config.server_name.clone(),
            server_version: env!("CARGO_PKG_VERSION").to_owned(),
            api_version: savesync_core::api::API_VERSION,
            manifest_format_version: MANIFEST_FORMAT_VERSION,
            tls_fingerprint: self.fingerprint,
            features,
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
            self.warn_disk_low(available);
            return Err(ApiError::insufficient_storage("plus assez d'espace sur le serveur"));
        }
        Ok(())
    }
}

impl AppState {
    pub fn warn_disk_low(&self, available: u64) {
        notify::send(
            self,
            notify::Event::DiskLow,
            "disk",
            notify::Message {
                title: "SaveSync : disque presque plein".into(),
                body: format!(
                    "Il reste {} Mo sur le disque des sauvegardes du serveur « {} ». Les nouvelles sauvegardes \
                     seront refusées sous {} Mo.",
                    available / (1024 * 1024),
                    self.config.server_name,
                    self.config.min_free_bytes / (1024 * 1024)
                ),
                urgent: true,
            },
        );
    }
}

impl std::ops::Deref for AppState {
    type Target = Inner;

    fn deref(&self) -> &Inner {
        &self.inner
    }
}
