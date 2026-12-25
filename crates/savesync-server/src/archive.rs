use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, params};
use savesync_core::ids::{DeviceId, SnapshotId};
use savesync_core::snapshot::SnapshotManifest;
use savesync_core::time::UnixMillis;
use savesync_core::{GameKey, SaveLocation, Sha256, Sha256Hasher};
use serde::{Deserialize, Serialize};
use zip::write::SimpleFileOptions;

use crate::api::snapshots::{ascii_file_name, zip_path, zip_time};
use crate::audit::{self, Actor};
use crate::blobs::{BlobStore, StoredBlob};
use crate::config::Config;
use crate::db::{DEFAULT_USER_ID, Db};
use crate::locations;
use crate::repo::{self, immediate, parse_col, to_i64, to_u64};
use crate::retention::{self, Policy};

pub const INDEX_NAME: &str = "savesync-archive.json";
/// Un index décompressé plus gros vient d'une archive piégée, pas d'un vrai serveur.
const MAX_INDEX_BYTES: u64 = 256 * 1024 * 1024;
pub const FORMAT: &str = "savesync-archive";
pub const FORMAT_VERSION: u32 = 1;
const README_NAME: &str = "LISEZMOI.txt";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchivedSnapshot {
    pub id: SnapshotId,
    pub seq: u64,
    pub parent: Option<SnapshotId>,
    pub device: DeviceId,
    pub created_at_ms: i64,
    pub captured_at_ms: i64,
    pub reason: String,
    pub file_count: u64,
    pub total_size: u64,
    pub manifest_sha256: Sha256,
    pub pinned: bool,
    #[serde(default)]
    pub pinned_by: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub conflict_with: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchivedGame {
    pub key: GameKey,
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<GameKey>,
    #[serde(default)]
    pub keep_last: Option<u32>,
    #[serde(default)]
    pub needs_review: bool,
    pub head: Option<SnapshotId>,
    pub next_seq: u64,
    pub snapshots: Vec<ArchivedSnapshot>,
    #[serde(
        default,
        deserialize_with = "savesync_core::save_location::lenient_locations",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub save_locations: Vec<SaveLocation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchivedBlob {
    pub sha256: Sha256,
    pub size: u64,
    #[serde(skip)]
    pub stored_size: u64,
}

/// Ni corbeille, ni appareils, ni notifications : les appareils se relient au nouveau serveur (autre certificat).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveIndex {
    pub format: String,
    pub format_version: u32,
    pub server_version: String,
    pub server_name: String,
    pub created_at_ms: i64,
    pub retention: Policy,
    pub games: Vec<ArchivedGame>,
    pub blobs: Vec<ArchivedBlob>,
}

pub fn blob_entry_name(hash: &Sha256) -> String {
    let hex = hash.to_hex();
    format!("blobs/{}/{}/{hex}", &hex[0..2], &hex[2..4])
}

pub fn collect_index(conn: &Connection, server_name: &str) -> rusqlite::Result<ArchiveIndex> {
    let tx = conn.unchecked_transaction()?;
    let mut games = Vec::new();
    {
        let mut statement = tx.prepare(
            "SELECT id, key, name, keep_last, needs_review, head_snapshot_id, next_seq FROM games \
             WHERE deleted_at_ms IS NULL ORDER BY key",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    parse_col::<GameKey>(row, 1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                    row.get::<_, bool>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, i64>(6)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (id, key, name, keep_last, needs_review, head, next_seq) in rows {
            let aliases = repo::aliases_of(&tx, id)?
                .into_iter()
                .filter_map(|alias| alias.parse().ok())
                .collect();
            let mut snapshots_statement = tx.prepare_cached(
                "SELECT id, seq, parent, device_id, created_at_ms, captured_at_ms, reason, file_count, total_size, \
                 manifest_sha256, pinned, pinned_by, label, conflict_with FROM snapshots \
                 WHERE game_id = ?1 AND deleted_at_ms IS NULL ORDER BY seq",
            )?;
            let snapshots = snapshots_statement
                .query_map([id], |row| {
                    let parent: Option<String> = row.get(2)?;
                    Ok(ArchivedSnapshot {
                        id: parse_col(row, 0)?,
                        seq: to_u64(row.get(1)?),
                        parent: parent.and_then(|p| p.parse().ok()),
                        device: parse_col(row, 3)?,
                        created_at_ms: row.get(4)?,
                        captured_at_ms: row.get(5)?,
                        reason: row.get(6)?,
                        file_count: to_u64(row.get(7)?),
                        total_size: to_u64(row.get(8)?),
                        manifest_sha256: parse_col(row, 9)?,
                        pinned: row.get(10)?,
                        pinned_by: row.get(11)?,
                        label: row.get(12)?,
                        conflict_with: row.get(13)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            games.push(ArchivedGame {
                key,
                name,
                aliases,
                keep_last: keep_last.and_then(|n| u32::try_from(n).ok()),
                needs_review,
                head: head.and_then(|h| h.parse().ok()),
                next_seq: to_u64(next_seq),
                snapshots,
                save_locations: locations::list(&tx, id)?,
            });
        }
    }
    let blobs = {
        let mut statement = tx.prepare(
            "SELECT b.sha256, b.size, b.stored_size FROM blobs b WHERE EXISTS (SELECT 1 FROM snapshot_blobs sb \
             JOIN snapshots s ON s.id = sb.snapshot_id JOIN games g ON g.id = s.game_id \
             WHERE sb.sha256 = b.sha256 AND s.deleted_at_ms IS NULL AND g.deleted_at_ms IS NULL) ORDER BY b.sha256",
        )?;
        statement
            .query_map([], |row| {
                Ok(ArchivedBlob {
                    sha256: parse_col(row, 0)?,
                    size: to_u64(row.get(1)?),
                    stored_size: to_u64(row.get(2)?),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let retention = retention::global_policy(&tx)?;
    tx.commit()?;
    Ok(ArchiveIndex {
        format: FORMAT.into(),
        format_version: FORMAT_VERSION,
        server_version: env!("CARGO_PKG_VERSION").into(),
        server_name: server_name.into(),
        created_at_ms: UnixMillis::now().0,
        retention,
        games,
        blobs,
    })
}

/// Blobs copiés tels quels (déjà compressés) : l'archive se relit avec `unzip` puis `zstd -d`.
pub fn write_full(store: &BlobStore, index: &ArchiveIndex, writer: impl Write) -> io::Result<()> {
    let mut zip = zip::ZipWriter::new_stream(writer);
    let deflated = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let stored = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    zip.start_file(INDEX_NAME, deflated).map_err(io::Error::other)?;
    serde_json::to_writer_pretty(&mut zip, index).map_err(io::Error::other)?;
    for blob in &index.blobs {
        zip.start_file(
            blob_entry_name(&blob.sha256),
            stored.large_file(blob.stored_size >= u64::from(u32::MAX)),
        )
        .map_err(io::Error::other)?;
        io::copy(&mut File::open(store.path_for(&blob.sha256))?, &mut zip)?;
    }
    let mut writer = zip.finish().map_err(io::Error::other)?.into_inner();
    writer.flush()
}

pub struct ReadableGame {
    pub name: String,
    pub key: GameKey,
    pub manifest: SnapshotManifest,
    pub manifest_bytes: Vec<u8>,
}

/// Noms acceptés par Windows, macOS et Linux ; deux jeux de même nom restent distincts grâce à la clé.
pub fn folder_name(name: &str, key: &GameKey) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .take(80)
        .collect();
    let cleaned = cleaned.trim().trim_end_matches(['.', ' ']).to_owned();
    let key = ascii_file_name(&key.to_string());
    if cleaned.is_empty() {
        key
    } else {
        format!("{cleaned} [{key}]")
    }
}

pub fn load_readable(store: &BlobStore, heads: Vec<(String, GameKey, Sha256)>) -> io::Result<Vec<ReadableGame>> {
    let mut games = Vec::with_capacity(heads.len());
    for (name, key, hash) in heads {
        let bytes = store.read_all(&hash)?;
        if Sha256::digest(&bytes) != hash {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("manifeste {hash} abîmé"),
            ));
        }
        let manifest = SnapshotManifest::from_canonical_json(&bytes)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
        games.push(ReadableGame {
            name,
            key,
            manifest,
            manifest_bytes: bytes,
        });
    }
    Ok(games)
}

fn readme(server_name: &str, now: UnixMillis) -> String {
    let (year, month, day) = crate::api::snapshots::civil_from_days(now.0.div_euclid(86_400_000));
    format!(
        "Sauvegardes exportées depuis SaveSync-Server « {server_name} » le {day:02}/{month:02}/{year}.\r\n\
         \r\n\
         Chaque dossier contient la version actuelle des sauvegardes d'un jeu. Le premier niveau indique leur\r\n\
         emplacement d'origine :\r\n\
         \r\n\
         winAppData          %APPDATA% (Windows)\r\n\
         winLocalAppData     %LOCALAPPDATA% (Windows)\r\n\
         winLocalAppDataLow  %USERPROFILE%\\AppData\\LocalLow (Windows)\r\n\
         winDocuments        dossier Documents (Windows)\r\n\
         winPublic           C:\\Users\\Public (Windows)\r\n\
         winProgramData      C:\\ProgramData (Windows)\r\n\
         winDir              C:\\Windows (Windows)\r\n\
         home                dossier personnel (Linux)\r\n\
         xdgData             ~/.local/share (Linux)\r\n\
         xdgConfig           ~/.config (Linux)\r\n\
         root, base          dossier de la bibliothèque, dossier d'installation du jeu\r\n\
         \r\n\
         Pour remettre une sauvegarde en place à la main : fermez le jeu, gardez une copie des fichiers actuels,\r\n\
         puis copiez le contenu du dossier à l'emplacement correspondant. Sous Proton, ces emplacements Windows se\r\n\
         trouvent dans le dossier compatdata/<numéro du jeu>/pfx/drive_c/users/steamuser du jeu.\r\n\
         \r\n\
         manifest.json donne pour chaque fichier son empreinte SHA-256 (vérifiable avec sha256sum ou\r\n\
         Get-FileHash) et sa date de modification.\r\n"
    )
}

pub fn write_readable(
    store: &BlobStore,
    games: &[ReadableGame],
    server_name: &str,
    writer: impl Write,
) -> io::Result<()> {
    let mut zip = zip::ZipWriter::new_stream(writer);
    let deflated = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let now = UnixMillis::now();
    zip.start_file(README_NAME, deflated.last_modified_time(zip_time(now)))
        .map_err(io::Error::other)?;
    zip.write_all(readme(server_name, now).as_bytes())?;
    let mut used = HashSet::new();
    for game in games {
        let mut folder = folder_name(&game.name, &game.key);
        while !used.insert(folder.to_lowercase()) {
            folder.push('_');
        }
        for entry in &game.manifest.entries {
            let options = deflated
                .large_file(entry.size >= u64::from(u32::MAX))
                .last_modified_time(zip_time(entry.mtime_ms));
            zip.start_file(format!("{folder}/{}", zip_path(&entry.path)), options)
                .map_err(io::Error::other)?;
            let mut reader = store.open_reader(&entry.sha256)?;
            let mut hasher = Sha256Hasher::new();
            let mut buffer = vec![0u8; 64 * 1024];
            loop {
                let read = reader.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                hasher.update(&buffer[..read]);
                zip.write_all(&buffer[..read])?;
            }
            if hasher.finalize() != entry.sha256 {
                tracing::error!("blob {} abîmé sur le disque", entry.sha256);
                return Err(io::Error::new(io::ErrorKind::InvalidData, "blob abîmé"));
            }
        }
        zip.start_file(
            format!("{folder}/manifest.json"),
            deflated.last_modified_time(zip_time(game.manifest.created_at_ms)),
        )
        .map_err(io::Error::other)?;
        zip.write_all(&game.manifest_bytes)?;
    }
    let mut writer = zip.finish().map_err(io::Error::other)?.into_inner();
    writer.flush()
}

pub fn export_to_file(config: &Config, target: &Path) -> Result<ArchiveIndex, String> {
    let db = Db::open(&config.db_path).map_err(|e| e.to_string())?;
    let store = BlobStore::open(config.blobs_dir(), config.tmp_dir(), config.zstd_level).map_err(|e| e.to_string())?;
    let index = db
        .call_blocking(|conn| collect_index(conn, &config.server_name))
        .map_err(|e| e.to_string())?;
    let name = target
        .file_name()
        .ok_or_else(|| "nom de fichier attendu".to_owned())?
        .to_string_lossy()
        .into_owned();
    let tmp = target.with_file_name(format!(".{name}.tmp"));
    let result = (|| -> io::Result<()> {
        let file = File::create(&tmp)?;
        write_full(&store, &index, io::BufWriter::new(&file))?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, target)
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{} : {e}", target.display()));
    }
    db.call_blocking(|conn| {
        audit::record(
            conn,
            Actor::System,
            "export",
            Some(&target.display().to_string()),
            Some(&format!(
                "archive complète : {} jeu(x), {} fichier(s)",
                index.games.len(),
                index.blobs.len()
            )),
        )
    })
    .map_err(|e| e.to_string())?;
    Ok(index)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportReport {
    pub games: usize,
    pub snapshots: usize,
    pub blobs: usize,
    /// Versions dont un fichier manquait déjà sur le serveur d'origine.
    pub skipped: Vec<String>,
}

fn import_blob(
    store: &BlobStore,
    archive: &mut zip::ZipArchive<File>,
    blob: &ArchivedBlob,
) -> Result<StoredBlob, String> {
    let name = blob_entry_name(&blob.sha256);
    let entry = archive
        .by_name(&name)
        .map_err(|_| format!("{name} absent de l'archive"))?;
    let mut decoder = zstd::stream::read::Decoder::new(entry).map_err(|e| format!("{name} : {e}"))?;
    let mut writer = store.begin(blob.sha256, u64::MAX).map_err(|e| e.to_string())?;
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = decoder
            .read(&mut buffer)
            .map_err(|e| format!("{name} illisible : {e}"))?;
        if read == 0 {
            break;
        }
        writer
            .write_chunk(&buffer[..read])
            .map_err(|e| format!("{name} : {e}"))?;
        if writer.size() > blob.size {
            return Err(format!("{name} : plus long que les {} octets annoncés", blob.size));
        }
    }
    if writer.size() != blob.size {
        return Err(format!("{name} : taille {} au lieu de {}", writer.size(), blob.size));
    }
    writer.finish().map_err(|e| format!("{name} : {e}"))
}

const NOT_EMPTY: &str = "ce serveur a déjà des sauvegardes : l'import se fait dans un serveur vide";

fn occupied(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM games) OR EXISTS (SELECT 1 FROM snapshots)",
        [],
        |row| row.get(0),
    )
}

/// La base n'est remplie qu'à la fin, en une transaction : une coupure en cours d'import laisse le serveur vide.
pub fn import(config: &Config, path: &Path) -> Result<ImportReport, String> {
    let db = Db::open(&config.db_path).map_err(|e| e.to_string())?;
    let store = BlobStore::open(config.blobs_dir(), config.tmp_dir(), config.zstd_level).map_err(|e| e.to_string())?;
    if db.call_blocking(|conn| occupied(conn)).map_err(|e| e.to_string())? {
        return Err(NOT_EMPTY.into());
    }
    let file = File::open(path).map_err(|e| format!("{} : {e}", path.display()))?;
    let archive_size = file.metadata().map_err(|e| format!("{} : {e}", path.display()))?.len();
    if let Ok(available) = fs4::available_space(&config.data_dir)
        && available < archive_size.saturating_add(config.min_free_bytes)
    {
        return Err(format!(
            "espace insuffisant dans {} : {} Mo libres pour une archive de {} Mo",
            config.data_dir.display(),
            available / (1024 * 1024),
            archive_size / (1024 * 1024)
        ));
    }
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("{} : archive illisible ({e})", path.display()))?;
    let index: ArchiveIndex = {
        let entry = archive
            .by_name(INDEX_NAME)
            .map_err(|_| format!("{INDEX_NAME} absent : ce n'est pas une archive SaveSync"))?;
        serde_json::from_reader(entry.take(MAX_INDEX_BYTES))
            .map_err(|e| format!("{INDEX_NAME} illisible ou trop gros : {e}"))?
    };
    if index.format != FORMAT {
        return Err("ce n'est pas une archive SaveSync".into());
    }
    if index.format_version == 0 || index.format_version > FORMAT_VERSION {
        return Err(format!(
            "archive au format {}, créée par une version plus récente de SaveSync-Server : mettez ce serveur à jour",
            index.format_version
        ));
    }
    let mut report = ImportReport::default();
    let mut stored_blobs = Vec::with_capacity(index.blobs.len());
    for blob in &index.blobs {
        stored_blobs.push((blob.sha256, import_blob(&store, &mut archive, blob)?));
        report.blobs += 1;
    }
    let available: HashSet<Sha256> = index.blobs.iter().map(|b| b.sha256).collect();
    let mut manifests: HashMap<SnapshotId, Verified> = HashMap::new();
    for game in &index.games {
        for snapshot in &game.snapshots {
            let hash = snapshot.manifest_sha256;
            let label = format!("{} n° {}", game.name, snapshot.seq);
            if !available.contains(&hash) {
                report.skipped.push(label);
                continue;
            }
            let bytes = store.read_all(&hash).map_err(|e| format!("{label} : {e}"))?;
            if Sha256::digest(&bytes) != hash {
                return Err(format!("{label} : manifeste abîmé"));
            }
            let manifest = SnapshotManifest::from_canonical_json(&bytes)
                .map_err(|e| format!("{label} : manifeste refusé ({e})"))?;
            if manifest.id != snapshot.id {
                return Err(format!("{label} : manifeste d'une autre version"));
            }
            let mut hashes: BTreeSet<Sha256> = manifest.entries.iter().map(|e| e.sha256).collect();
            if !hashes.iter().all(|h| available.contains(h)) {
                report.skipped.push(label);
                continue;
            }
            hashes.insert(hash);
            manifests.insert(snapshot.id, Verified { manifest, hashes });
        }
    }
    let counts = db.call_blocking(|conn| insert_index(conn, &index, &stored_blobs, &manifests))?;
    report.games = counts.0;
    report.snapshots = counts.1;
    let detail = format!(
        "{} jeu(x), {} version(s), {} fichier(s) depuis « {} »",
        report.games, report.snapshots, report.blobs, index.server_name
    );
    db.call_blocking(|conn| audit::record(conn, Actor::System, "import", None, Some(&detail)))
        .map_err(|e| e.to_string())?;
    Ok(report)
}

struct Verified {
    manifest: SnapshotManifest,
    hashes: BTreeSet<Sha256>,
}

/// L'index n'est pas signé : hors `seq`, épingle, étiquette et `conflict_with`, tout est relu dans le manifeste.
fn insert_index(
    conn: &mut Connection,
    index: &ArchiveIndex,
    stored_blobs: &[(Sha256, StoredBlob)],
    manifests: &HashMap<SnapshotId, Verified>,
) -> Result<(usize, usize), String> {
    let tx = immediate(conn).map_err(|e| format!("base : {e}"))?;
    if occupied(&tx).map_err(|e| format!("base : {e}"))? {
        return Err(NOT_EMPTY.into());
    }
    let counts = fill(&tx, index, stored_blobs, manifests).map_err(|e| format!("base : {e}"))?;
    tx.commit().map_err(|e| format!("base : {e}"))?;
    Ok(counts)
}

fn fill(
    tx: &Connection,
    index: &ArchiveIndex,
    stored_blobs: &[(Sha256, StoredBlob)],
    manifests: &HashMap<SnapshotId, Verified>,
) -> rusqlite::Result<(usize, usize)> {
    for (hash, stored) in stored_blobs {
        repo::insert_blob(tx, hash, *stored)?;
    }
    retention::set_global_policy(tx, index.retention)?;
    let now = UnixMillis::now().0;
    let mut snapshots = 0;
    for game in &index.games {
        let kept: Vec<&ArchivedSnapshot> = game
            .snapshots
            .iter()
            .filter(|s| manifests.contains_key(&s.id))
            .collect();
        let head = game
            .head
            .filter(|h| kept.iter().any(|s| s.id == *h))
            .or_else(|| kept.iter().max_by_key(|s| s.seq).map(|s| s.id));
        tx.execute(
            "INSERT INTO games (user_id, key, name, head_snapshot_id, needs_review, keep_last, next_seq, \
             created_at_ms, updated_at_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
            params![
                DEFAULT_USER_ID,
                game.key.to_string(),
                game.name,
                head.map(|h| h.to_string()),
                game.needs_review,
                game.keep_last,
                to_i64(game.next_seq.max(kept.iter().map(|s| s.seq + 1).max().unwrap_or(1))),
                now
            ],
        )?;
        let game_id = tx.last_insert_rowid();
        for alias in &game.aliases {
            tx.execute(
                "INSERT OR IGNORE INTO game_aliases (user_id, alias, game_id) VALUES (?1, ?2, ?3)",
                params![DEFAULT_USER_ID, alias.to_string(), game_id],
            )?;
        }
        for location in &game.save_locations {
            locations::insert_archived(tx, game_id, location)?;
        }
        for snapshot in kept {
            let verified = &manifests[&snapshot.id];
            let manifest = &verified.manifest;
            tx.execute(
                "INSERT INTO snapshots (id, game_id, seq, parent, device_id, created_at_ms, captured_at_ms, reason, \
                 file_count, total_size, manifest_sha256, pinned, pinned_by, label, conflict_with) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
                params![
                    snapshot.id.to_string(),
                    game_id,
                    to_i64(snapshot.seq),
                    manifest.parent.map(|p| p.to_string()),
                    manifest.device.to_string(),
                    manifest.created_at_ms.0,
                    manifest.captured_at_ms.0,
                    repo::enum_to_text(&manifest.reason),
                    to_i64(manifest.file_count() as u64),
                    to_i64(manifest.total_size()),
                    snapshot.manifest_sha256.to_hex(),
                    snapshot.pinned,
                    snapshot.pinned_by,
                    snapshot.label,
                    snapshot.conflict_with,
                ],
            )?;
            let mut statement =
                tx.prepare_cached("INSERT OR IGNORE INTO snapshot_blobs (snapshot_id, sha256) VALUES (?1, ?2)")?;
            for hash in &verified.hashes {
                statement.execute(params![snapshot.id.to_string(), hash.to_hex()])?;
            }
            snapshots += 1;
        }
    }
    Ok((index.games.len(), snapshots))
}

pub fn default_export_name(now: UnixMillis, kind: &str) -> PathBuf {
    let (year, month, day) = crate::api::snapshots::civil_from_days(now.0.div_euclid(86_400_000));
    PathBuf::from(format!("savesync-{kind}-{year:04}{month:02}{day:02}.zip"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_names() {
        let key: GameKey = "steam:620".parse().unwrap();
        assert_eq!(folder_name("Portal 2", &key), "Portal 2 [steam-620]");
        assert_eq!(folder_name("A/B: C?. ", &key), "A_B_ C_ [steam-620]");
        assert_eq!(folder_name("...", &key), "steam-620");
        let key: GameKey = "nonsteam:ведьмак-3".parse().unwrap();
        assert_eq!(folder_name("Ведьмак 3", &key), "Ведьмак 3 [nonsteam---------3]");
        assert_eq!(
            blob_entry_name(&Sha256::digest(b"")),
            "blobs/e3/b0/e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn index_round_trip() {
        let index = ArchiveIndex {
            format: FORMAT.into(),
            format_version: FORMAT_VERSION,
            server_version: "0.2.0".into(),
            server_name: "Tower".into(),
            created_at_ms: 1,
            retention: Policy::default(),
            games: Vec::new(),
            blobs: vec![ArchivedBlob {
                sha256: Sha256::digest(b"x"),
                size: 1,
                stored_size: 10,
            }],
        };
        let json = serde_json::to_string(&index).unwrap();
        assert!(!json.contains("stored_size"));
        let back: ArchiveIndex = serde_json::from_str(&json).unwrap();
        assert_eq!(back.blobs[0].sha256, index.blobs[0].sha256);
    }
}
