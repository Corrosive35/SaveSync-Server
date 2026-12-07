use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use savesync_core::api::UploadSession;
use savesync_core::{DeviceId, Sha256, UnixMillis, UploadId};

use crate::blobs::BlobWriter;

/// Au-delà, la session la plus ancienne et inactive de l'appareil est abandonnée.
pub const PER_DEVICE: usize = 4;
/// Chaque session garde un encodeur zstd en mémoire : le total est borné.
pub const TOTAL: usize = 16;
pub const IDLE_TTL_MS: i64 = 24 * 3600 * 1000;

pub struct Upload {
    pub id: UploadId,
    pub device: DeviceId,
    pub sha256: Sha256,
    pub size: u64,
    offset: AtomicU64,
    touched_at_ms: AtomicI64,
    writer: tokio::sync::Mutex<Option<BlobWriter>>,
}

impl Upload {
    pub fn new(device: DeviceId, sha256: Sha256, size: u64, writer: BlobWriter, now: UnixMillis) -> Self {
        Self {
            id: UploadId::generate(),
            device,
            sha256,
            size,
            offset: AtomicU64::new(writer.size()),
            touched_at_ms: AtomicI64::new(now.0),
            writer: tokio::sync::Mutex::new(Some(writer)),
        }
    }

    pub fn offset(&self) -> u64 {
        self.offset.load(Ordering::SeqCst)
    }

    pub fn set_offset(&self, offset: u64) {
        self.offset.store(offset, Ordering::SeqCst);
    }

    pub fn touch(&self, now: UnixMillis) {
        self.touched_at_ms.fetch_max(now.0, Ordering::SeqCst);
    }

    pub fn touched_at(&self) -> UnixMillis {
        UnixMillis(self.touched_at_ms.load(Ordering::SeqCst))
    }

    /// `None` : session terminée ou abandonnée pendant l'attente.
    pub fn writer(&self) -> &tokio::sync::Mutex<Option<BlobWriter>> {
        &self.writer
    }

    fn busy(&self) -> bool {
        self.writer.try_lock().is_err()
    }

    pub fn session(&self) -> UploadSession {
        UploadSession {
            id: self.id,
            sha256: self.sha256,
            size: self.size,
            offset: self.offset(),
            expires_at_ms: UnixMillis(self.touched_at().0.saturating_add(IDLE_TTL_MS)),
        }
    }
}

pub enum Opened {
    Created(Arc<Upload>),
    Existing(Arc<Upload>),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Full;

#[derive(Default)]
pub struct Uploads {
    sessions: Mutex<HashMap<UploadId, Arc<Upload>>>,
    /// Deux fins du même blob ne s'écrivent pas l'une sur l'autre.
    pub finishing: tokio::sync::Mutex<()>,
}

impl Uploads {
    fn sessions(&self) -> MutexGuard<'_, HashMap<UploadId, Arc<Upload>>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Celle d'un autre appareil est introuvable, comme une session inconnue.
    pub fn find(&self, id: &UploadId, device: DeviceId) -> Option<Arc<Upload>> {
        self.sessions().get(id).filter(|u| u.device == device).cloned()
    }

    /// Les sessions abandonnées sont rendues à l'appelant : leur fichier partiel disparaît quand il les lâche.
    pub fn open(&self, upload: Upload) -> (Result<Opened, Full>, Vec<Arc<Upload>>) {
        let mut sessions = self.sessions();
        let same = sessions
            .values()
            .find(|u| u.device == upload.device && u.sha256 == upload.sha256 && u.size == upload.size);
        if let Some(existing) = same {
            return (Ok(Opened::Existing(Arc::clone(existing))), vec![Arc::new(upload)]);
        }
        let mut evicted = Vec::new();
        let mut mine: Vec<&Arc<Upload>> = sessions.values().filter(|u| u.device == upload.device).collect();
        if mine.len() >= PER_DEVICE {
            mine.retain(|u| !u.busy());
            mine.sort_by_key(|u| u.touched_at());
            let excess = sessions.values().filter(|u| u.device == upload.device).count() + 1 - PER_DEVICE;
            let victims: Vec<UploadId> = mine.iter().take(excess).map(|u| u.id).collect();
            if victims.len() < excess {
                return (Err(Full), vec![Arc::new(upload)]);
            }
            for id in victims {
                evicted.extend(sessions.remove(&id));
            }
        }
        if sessions.len() >= TOTAL {
            return (Err(Full), vec![Arc::new(upload)]);
        }
        let upload = Arc::new(upload);
        sessions.insert(upload.id, Arc::clone(&upload));
        (Ok(Opened::Created(upload)), evicted)
    }

    pub fn remove(&self, id: &UploadId) -> Option<Arc<Upload>> {
        self.sessions().remove(id)
    }

    pub fn expire(&self, now: UnixMillis) -> Vec<Arc<Upload>> {
        let mut sessions = self.sessions();
        let expired: Vec<UploadId> = sessions
            .values()
            .filter(|u| now.0.saturating_sub(u.touched_at().0) >= IDLE_TTL_MS && !u.busy())
            .map(|u| u.id)
            .collect();
        expired.iter().filter_map(|id| sessions.remove(id)).collect()
    }

    pub fn len(&self) -> usize {
        self.sessions().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blobs::BlobStore;

    fn upload(store: &BlobStore, device: DeviceId, content: &[u8], now: i64) -> Upload {
        let hash = Sha256::digest(content);
        let writer = store.begin(hash, content.len() as u64).unwrap();
        Upload::new(device, hash, content.len() as u64, writer, UnixMillis(now))
    }

    fn created(opened: (Result<Opened, Full>, Vec<Arc<Upload>>)) -> (Arc<Upload>, Vec<Arc<Upload>>) {
        match opened {
            (Ok(Opened::Created(upload)), evicted) => (upload, evicted),
            _ => panic!("session créée attendue"),
        }
    }

    #[test]
    fn owner_only_dedup_eviction_and_expiry() {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::open(dir.path().join("blobs"), dir.path().join("tmp"), 3).unwrap();
        let tmp_count = || std::fs::read_dir(dir.path().join("tmp")).unwrap().count();
        let uploads = Uploads::default();
        let pc = DeviceId::generate();
        let deck = DeviceId::generate();

        let (first, _) = created(uploads.open(upload(&store, pc, b"a", 1_000)));
        assert!(uploads.find(&first.id, pc).is_some());
        assert!(uploads.find(&first.id, deck).is_none());
        match uploads.open(upload(&store, pc, b"a", 2_000)) {
            (Ok(Opened::Existing(same)), dropped) => {
                assert_eq!(same.id, first.id);
                drop(dropped);
            }
            _ => panic!("même session attendue"),
        }
        assert_eq!(tmp_count(), 1, "le doublon ne laisse rien");
        created(uploads.open(upload(&store, deck, b"a", 1_000)));

        for (i, content) in [b"b", b"c", b"d"].iter().enumerate() {
            created(uploads.open(upload(&store, pc, *content, 3_000 + i as i64)));
        }
        let (_, evicted) = created(uploads.open(upload(&store, pc, b"e", 9_000)));
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].id, first.id, "la plus ancienne part");
        drop((evicted, first));
        assert_eq!(uploads.len(), 5);
        assert_eq!(tmp_count(), 5);

        let (busy, _) = created(uploads.open(upload(&store, deck, b"f", 1_000)));
        let guard = busy.writer().try_lock().unwrap();
        let expired = uploads.expire(UnixMillis(1_000 + IDLE_TTL_MS));
        assert_eq!(expired.len(), 1, "seule la session libre et ancienne du Deck expire");
        drop(expired);
        drop(guard);
        assert_eq!(uploads.expire(UnixMillis(1_000 + IDLE_TTL_MS)).len(), 1);
        assert_eq!(uploads.expire(UnixMillis(10_000 + IDLE_TTL_MS)).len(), 4);
        drop(busy);
        assert!(uploads.is_empty());
        assert_eq!(tmp_count(), 0);
    }

    #[test]
    fn total_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::open(dir.path().join("blobs"), dir.path().join("tmp"), 3).unwrap();
        let uploads = Uploads::default();
        for i in 0..TOTAL {
            created(uploads.open(upload(&store, DeviceId::generate(), &i.to_le_bytes(), 0)));
        }
        let (refused, dropped) = uploads.open(upload(&store, DeviceId::generate(), b"en trop", 0));
        assert!(matches!(refused, Err(Full)));
        drop(dropped);
        assert_eq!(std::fs::read_dir(dir.path().join("tmp")).unwrap().count(), TOTAL);
    }
}
