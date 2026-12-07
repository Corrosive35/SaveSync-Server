use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use savesync_core::{Sha256, Sha256Hasher};
use thiserror::Error;
use uuid::Uuid;

const TMP_SUFFIX: &str = ".tmp";

pub type BlobReader = zstd::stream::read::Decoder<'static, BufReader<File>>;

#[derive(Debug, Clone)]
pub struct BlobStore {
    root: PathBuf,
    tmp: PathBuf,
    level: i32,
}

#[derive(Debug, Error)]
pub enum BlobWriteError {
    #[error("empreinte attendue {expected}, reçue {actual}")]
    HashMismatch { expected: Sha256, actual: Sha256 },
    #[error("fichier trop gros (plus de {0} octets)")]
    TooLarge(u64),
    #[error(transparent)]
    Io(#[from] io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoredBlob {
    pub size: u64,
    pub stored_size: u64,
}

impl BlobStore {
    pub fn open(root: impl Into<PathBuf>, tmp: impl Into<PathBuf>, level: i32) -> io::Result<Self> {
        let store = Self {
            root: root.into(),
            tmp: tmp.into(),
            level,
        };
        fs::create_dir_all(&store.root)?;
        fs::create_dir_all(&store.tmp)?;
        Ok(store)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn path_for(&self, hash: &Sha256) -> PathBuf {
        let hex = hash.to_hex();
        self.root.join(&hex[0..2]).join(&hex[2..4]).join(hex)
    }

    pub fn exists(&self, hash: &Sha256) -> bool {
        self.path_for(hash).is_file()
    }

    /// À appeler au démarrage, avant d'accepter des envois.
    pub fn cleanup_tmp(&self) -> io::Result<usize> {
        let mut removed = 0;
        for entry in fs::read_dir(&self.tmp)? {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                fs::remove_file(entry.path())?;
                removed += 1;
            }
        }
        Ok(removed)
    }

    pub fn begin(&self, expected: Sha256, max_size: u64) -> io::Result<BlobWriter> {
        let tmp_path = self.tmp.join(format!("{}{TMP_SUFFIX}", Uuid::new_v4()));
        let file = File::create_new(&tmp_path)?;
        let encoder = zstd::stream::write::Encoder::new(BufWriter::with_capacity(256 * 1024, file), self.level);
        let encoder = match encoder {
            Ok(encoder) => encoder,
            Err(e) => {
                let _ = fs::remove_file(&tmp_path);
                return Err(e);
            }
        };
        Ok(BlobWriter {
            store: self.clone(),
            tmp_path: Some(tmp_path),
            encoder: Some(encoder),
            hasher: Sha256Hasher::new(),
            expected,
            max_size,
        })
    }

    pub fn write_bytes(&self, data: &[u8]) -> Result<(Sha256, StoredBlob), BlobWriteError> {
        let hash = Sha256::digest(data);
        let mut writer = self.begin(hash, u64::MAX)?;
        writer.write_chunk(data)?;
        let stored = writer.finish()?;
        Ok((hash, stored))
    }

    pub fn open_reader(&self, hash: &Sha256) -> io::Result<BlobReader> {
        let file = File::open(self.path_for(hash))?;
        zstd::stream::read::Decoder::with_buffer(BufReader::with_capacity(256 * 1024, file))
    }

    pub fn read_all(&self, hash: &Sha256) -> io::Result<Vec<u8>> {
        let mut data = Vec::new();
        self.open_reader(hash)?.read_to_end(&mut data)?;
        Ok(data)
    }

    pub fn remove(&self, hash: &Sha256) -> io::Result<()> {
        match fs::remove_file(self.path_for(hash)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Un blob abîmé est déplacé, jamais effacé : on peut encore tenter de le récupérer à la main.
    pub fn quarantine(&self, hash: &Sha256, dir: &Path) -> io::Result<()> {
        fs::create_dir_all(dir)?;
        let stamp = savesync_core::time::UnixMillis::now().0;
        fs::rename(self.path_for(hash), dir.join(format!("{}.{stamp}", hash.to_hex())))?;
        sync_dir(dir)
    }

    pub fn list(&self) -> io::Result<Vec<(Sha256, SystemTime)>> {
        let mut found = Vec::new();
        for level1 in read_dirs(&self.root)? {
            for level2 in read_dirs(&level1)? {
                for entry in fs::read_dir(&level2)? {
                    let entry = entry?;
                    let Ok(hash) = entry.file_name().to_string_lossy().parse::<Sha256>() else {
                        continue;
                    };
                    let metadata = entry.metadata()?;
                    if metadata.is_file() {
                        found.push((hash, metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH)));
                    }
                }
            }
        }
        Ok(found)
    }
}

fn read_dirs(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut dirs = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            dirs.push(entry.path());
        }
    }
    Ok(dirs)
}

pub struct BlobWriter {
    store: BlobStore,
    tmp_path: Option<PathBuf>,
    encoder: Option<zstd::stream::write::Encoder<'static, BufWriter<File>>>,
    hasher: Sha256Hasher,
    expected: Sha256,
    max_size: u64,
}

impl BlobWriter {
    pub fn write_chunk(&mut self, chunk: &[u8]) -> Result<(), BlobWriteError> {
        self.hasher.update(chunk);
        if self.hasher.bytes_hashed() > self.max_size {
            return Err(BlobWriteError::TooLarge(self.max_size));
        }
        let encoder = self
            .encoder
            .as_mut()
            .ok_or_else(|| io::Error::other("écriture close"))?;
        encoder.write_all(chunk)?;
        Ok(())
    }

    pub fn size(&self) -> u64 {
        self.hasher.bytes_hashed()
    }

    pub fn check_hash(&self) -> Result<(), BlobWriteError> {
        let actual = self.hasher.clone().finalize();
        if actual == self.expected {
            Ok(())
        } else {
            Err(BlobWriteError::HashMismatch {
                expected: self.expected,
                actual,
            })
        }
    }

    /// Empreinte vérifiée et fsync avant le renommage : un blob n'apparaît à son adresse que complet.
    pub fn finish(mut self) -> Result<StoredBlob, BlobWriteError> {
        self.check_hash()?;
        let encoder = self.encoder.take().ok_or_else(|| io::Error::other("écriture close"))?;
        let file = encoder.finish()?.into_inner().map_err(|e| e.into_error())?;
        file.sync_all()?;
        let stored_size = file.metadata()?.len();
        drop(file);

        let target = self.store.path_for(&self.expected);
        let dir = target
            .parent()
            .ok_or_else(|| io::Error::other("chemin de blob sans dossier"))?;
        let created = !dir.is_dir();
        fs::create_dir_all(dir)?;
        let tmp_path = self.tmp_path.take().ok_or_else(|| io::Error::other("écriture close"))?;
        if let Err(e) = fs::rename(&tmp_path, &target) {
            let _ = fs::remove_file(&tmp_path);
            return Err(e.into());
        }
        sync_dir(dir)?;
        if created {
            // Les dossiers `ab/` et `ab/cd/` viennent peut-être d'être créés : leurs entrées aussi doivent survivre.
            if let Some(parent) = dir.parent() {
                sync_dir(parent)?;
                if let Some(root) = parent.parent() {
                    sync_dir(root)?;
                }
            }
        }
        Ok(StoredBlob {
            size: self.hasher.bytes_hashed(),
            stored_size,
        })
    }
}

impl Drop for BlobWriter {
    fn drop(&mut self) {
        drop(self.encoder.take());
        if let Some(path) = self.tmp_path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

pub fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(dir)?.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
    Ok(())
}

pub fn write_file_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    let dir = path.parent().ok_or_else(|| io::Error::other("chemin sans dossier"))?;
    fs::create_dir_all(dir)?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dir.join(format!(".{name}.{}{TMP_SUFFIX}", Uuid::new_v4()));
    let result = (|| {
        let mut file = File::create_new(&tmp)?;
        restrict_permissions(&file)?;
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)?;
        sync_dir(dir)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Fichiers secrets (clé TLS) : lisibles par le seul propriétaire.
fn restrict_permissions(file: &File) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    {
        let _ = file;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, BlobStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::open(dir.path().join("blobs"), dir.path().join("tmp"), 3).unwrap();
        (dir, store)
    }

    fn tmp_count(dir: &tempfile::TempDir) -> usize {
        fs::read_dir(dir.path().join("tmp")).unwrap().count()
    }

    #[test]
    fn write_then_read() {
        let (dir, store) = store();
        let data = b"une save de jeu".repeat(1000);
        let (hash, stored) = store.write_bytes(&data).unwrap();
        assert_eq!(hash, Sha256::digest(&data));
        assert_eq!(stored.size, data.len() as u64);
        assert!(stored.stored_size < stored.size, "zstd compresse");
        let hex = hash.to_hex();
        assert!(
            store
                .path_for(&hash)
                .ends_with(format!("{}/{}/{hex}", &hex[0..2], &hex[2..4]))
        );
        assert_eq!(store.read_all(&hash).unwrap(), data);
        assert_eq!(store.list().unwrap().len(), 1);
        assert_eq!(tmp_count(&dir), 0);
        store.write_bytes(&data).unwrap();
        assert_eq!(store.read_all(&hash).unwrap(), data);
        store.remove(&hash).unwrap();
        store.remove(&hash).unwrap();
        assert!(!store.exists(&hash));
    }

    #[test]
    fn wrong_hash_leaves_nothing() {
        let (dir, store) = store();
        let expected = Sha256::digest(b"autre chose");
        let mut writer = store.begin(expected, u64::MAX).unwrap();
        writer.write_chunk(b"contenu").unwrap();
        assert!(matches!(writer.finish(), Err(BlobWriteError::HashMismatch { .. })));
        assert!(!store.exists(&expected));
        assert_eq!(tmp_count(&dir), 0);
    }

    #[test]
    fn interrupted_write_is_invisible() {
        let (dir, store) = store();
        let data = vec![42u8; 100_000];
        let hash = Sha256::digest(&data);
        let mut writer = store.begin(hash, u64::MAX).unwrap();
        writer.write_chunk(&data[..50_000]).unwrap();
        assert_eq!(tmp_count(&dir), 1);
        drop(writer);
        assert!(!store.exists(&hash));
        assert_eq!(tmp_count(&dir), 0);
    }

    #[test]
    fn size_limit_and_tmp_cleanup() {
        let (dir, store) = store();
        let mut writer = store.begin(Sha256::digest(b"x"), 4).unwrap();
        assert!(matches!(writer.write_chunk(b"12345"), Err(BlobWriteError::TooLarge(4))));
        drop(writer);
        fs::write(dir.path().join("tmp/orphelin.tmp"), b"coupure").unwrap();
        assert_eq!(store.cleanup_tmp().unwrap(), 1);
        assert_eq!(tmp_count(&dir), 0);
    }

    #[test]
    fn atomic_small_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tls/key.pem");
        write_file_atomic(&path, b"secret").unwrap();
        write_file_atomic(&path, b"secret 2").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"secret 2");
        assert_eq!(fs::read_dir(dir.path().join("tls")).unwrap().count(), 1);
    }
}
