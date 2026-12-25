use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::str::FromStr;

use rusqlite::types::Type;
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use savesync_core::api::{
    self, CreateSnapshotRequest, CreateSnapshotResponse, DeviceInfo, GameSummary, Platform, SnapshotSummary,
    UpdateGameRequest, UpdateSnapshotRequest,
};
use savesync_core::ids::{DeviceId, SnapshotId};
use savesync_core::registry::RegistryKeyPath;
use savesync_core::snapshot::{MANIFEST_FORMAT_VERSION, SnapshotManifest, SnapshotReason, validate_entries};
use savesync_core::time::UnixMillis;
use savesync_core::{GameKey, RootToken, Sha256};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::auth::Principal;
use crate::blobs::{BlobStore, BlobWriteError, StoredBlob};
use crate::db::{self, meta_keys};
use crate::error::{ApiError, ApiResult};
use crate::locations::{self, LocationChanges};
use crate::retention;

pub(crate) fn parse_col<T>(row: &Row<'_>, index: usize) -> rusqlite::Result<T>
where
    T: FromStr,
    T::Err: std::error::Error + Send + Sync + 'static,
{
    let text: String = row.get(index)?;
    text.parse()
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(index, Type::Text, Box::new(e)))
}

pub(crate) fn enum_to_text<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(text)) => text,
        _ => "unknown".into(),
    }
}

pub(crate) fn enum_from_text<T: DeserializeOwned>(text: &str) -> rusqlite::Result<T> {
    serde_json::from_value(serde_json::Value::String(text.to_owned()))
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, Type::Text, Box::new(e)))
}

pub(crate) fn to_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

pub(crate) fn to_u64(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

pub fn clean_display_name(name: &str) -> Option<String> {
    let name = name.trim();
    let count = name.chars().count();
    if count == 0 || count > api::MAX_DISPLAY_NAME_LEN || name.chars().any(char::is_control) {
        return None;
    }
    Some(name.to_owned())
}

pub fn default_keep_last(conn: &Connection) -> rusqlite::Result<u32> {
    Ok(db::get_meta(conn, meta_keys::DEFAULT_KEEP_LAST)?
        .and_then(|text| text.parse().ok())
        .filter(|n| *n >= 1)
        .unwrap_or(api::DEFAULT_KEEP_LAST))
}

#[derive(Debug, Clone)]
pub struct GameRow {
    pub id: i64,
    pub key: GameKey,
    pub name: String,
    pub head: Option<SnapshotId>,
    pub needs_review: bool,
    pub keep_last: Option<u32>,
    pub next_seq: u64,
}

pub(crate) const GAME_COLUMNS: &str =
    "g.id, g.key, g.name, g.head_snapshot_id, g.needs_review, g.keep_last, g.next_seq";

pub(crate) fn game_from_row(row: &Row<'_>) -> rusqlite::Result<GameRow> {
    let head: Option<String> = row.get(3)?;
    Ok(GameRow {
        id: row.get(0)?,
        key: parse_col(row, 1)?,
        name: row.get(2)?,
        head: head.and_then(|text| text.parse().ok()),
        needs_review: row.get(4)?,
        keep_last: row.get::<_, Option<i64>>(5)?.and_then(|n| u32::try_from(n).ok()),
        next_seq: to_u64(row.get(6)?),
    })
}

pub fn find_game(conn: &Connection, user_id: i64, key: &GameKey) -> rusqlite::Result<Option<GameRow>> {
    let key = key.to_string();
    let direct = conn
        .query_row(
            &format!(
                "SELECT {GAME_COLUMNS} FROM games g WHERE g.user_id = ?1 AND g.key = ?2 AND g.deleted_at_ms IS NULL"
            ),
            params![user_id, key],
            game_from_row,
        )
        .optional()?;
    if direct.is_some() {
        return Ok(direct);
    }
    conn.query_row(
        &format!(
            "SELECT {GAME_COLUMNS} FROM games g JOIN game_aliases a ON a.game_id = g.id \
             WHERE a.user_id = ?1 AND a.alias = ?2 AND g.deleted_at_ms IS NULL"
        ),
        params![user_id, key],
        game_from_row,
    )
    .optional()
}

pub fn require_game(conn: &Connection, user_id: i64, key: &GameKey) -> ApiResult<GameRow> {
    find_game(conn, user_id, key)?.ok_or_else(|| ApiError::not_found(format!("jeu inconnu : {key}")))
}

pub(crate) fn create_game(conn: &Connection, user_id: i64, key: &GameKey, name: &str) -> rusqlite::Result<GameRow> {
    let now = UnixMillis::now().0;
    conn.execute(
        "INSERT INTO games (user_id, key, name, created_at_ms, updated_at_ms) VALUES (?1, ?2, ?3, ?4, ?4)",
        params![user_id, key.to_string(), name, now],
    )?;
    Ok(GameRow {
        id: conn.last_insert_rowid(),
        key: key.clone(),
        name: name.to_owned(),
        head: None,
        needs_review: false,
        keep_last: None,
        next_seq: 1,
    })
}

pub fn game_summary(conn: &Connection, game: &GameRow) -> rusqlite::Result<GameSummary> {
    let mut statement = conn.prepare_cached("SELECT alias FROM game_aliases WHERE game_id = ?1 ORDER BY alias")?;
    let aliases = statement
        .query_map([game.id], |row| parse_col::<GameKey>(row, 0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let head = match game.head {
        Some(id) => snapshot_summary(conn, game, &id)?,
        None => None,
    };
    let snapshot_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM snapshots WHERE game_id = ?1 AND deleted_at_ms IS NULL",
        [game.id],
        |row| row.get(0),
    )?;
    Ok(GameSummary {
        key: game.key.clone(),
        name: game.name.clone(),
        aliases,
        head,
        snapshot_count: to_u64(snapshot_count),
        needs_review: game.needs_review,
        keep_last: match game.keep_last {
            Some(n) => n,
            None => default_keep_last(conn)?,
        },
        save_locations: locations::list(conn, game.id)?,
    })
}

pub fn list_games(conn: &Connection, user_id: i64) -> rusqlite::Result<Vec<GameSummary>> {
    let mut statement = conn.prepare(&format!(
        "SELECT {GAME_COLUMNS} FROM games g WHERE g.user_id = ?1 AND g.deleted_at_ms IS NULL"
    ))?;
    let games = statement
        .query_map([user_id], game_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut summaries = games
        .iter()
        .map(|game| game_summary(conn, game))
        .collect::<rusqlite::Result<Vec<_>>>()?;
    summaries.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.key.cmp(&b.key))
    });
    Ok(summaries)
}

pub fn aliases_of(conn: &Connection, game_id: i64) -> rusqlite::Result<BTreeSet<String>> {
    let mut statement = conn.prepare_cached("SELECT alias FROM game_aliases WHERE game_id = ?1")?;
    statement.query_map([game_id], |row| row.get(0))?.collect()
}

/// Un appareil n'a pas le droit de faire perdre une version : ni rétention réduite, ni alias retiré.
pub fn update_game(
    conn: &mut Connection,
    game: &GameRow,
    principal: Principal,
    update: UpdateGameRequest,
    remove_locations: &[String],
) -> ApiResult<(GameSummary, LocationChanges)> {
    let user_id = principal.user_id();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = UnixMillis::now().0;
    if let Principal::Device(_) = principal {
        if update.keep_last.is_some() {
            return Err(ApiError::forbidden(
                "la rétention se règle dans l'interface web du serveur",
            ));
        }
        if let Some(aliases) = &update.aliases {
            let wanted: BTreeSet<String> = aliases.iter().map(ToString::to_string).collect();
            if !aliases_of(&tx, game.id)?.is_subset(&wanted) {
                return Err(ApiError::forbidden(
                    "un appareil peut ajouter des alias, pas en retirer",
                ));
            }
        }
    }
    if let Some(name) = &update.name {
        let name = clean_display_name(name).ok_or_else(|| ApiError::bad_request("nom de jeu invalide"))?;
        tx.execute(
            "UPDATE games SET name = ?1, updated_at_ms = ?2 WHERE id = ?3",
            params![name, now, game.id],
        )?;
    }
    if let Some(aliases) = &update.aliases {
        let unique: BTreeSet<String> = aliases
            .iter()
            .filter(|alias| **alias != game.key)
            .map(ToString::to_string)
            .collect();
        for alias in &unique {
            let taken: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM games WHERE user_id = ?1 AND key = ?2 AND id <> ?3) \
                 OR EXISTS (SELECT 1 FROM game_aliases WHERE user_id = ?1 AND alias = ?2 AND game_id <> ?3)",
                params![user_id, alias, game.id],
                |row| row.get(0),
            )?;
            if taken {
                return Err(ApiError::new(
                    api::ErrorCode::AliasInUse,
                    format!("{alias} désigne déjà un autre jeu"),
                ));
            }
        }
        tx.execute("DELETE FROM game_aliases WHERE game_id = ?1", [game.id])?;
        for alias in &unique {
            tx.execute(
                "INSERT INTO game_aliases (user_id, alias, game_id) VALUES (?1, ?2, ?3)",
                params![user_id, alias, game.id],
            )?;
        }
    }
    if let Some(keep_last) = update.keep_last {
        if !(1..=retention::MAX_KEEP_LAST).contains(&keep_last) {
            return Err(ApiError::bad_request(format!(
                "keep_last : entre 1 et {}",
                retention::MAX_KEEP_LAST
            )));
        }
        retention::set_game_keep_last(&tx, game.id, keep_last)?;
        retention::apply(&tx, game.id, UnixMillis::now())?;
    }
    if let Some(needs_review) = update.needs_review {
        tx.execute(
            "UPDATE games SET needs_review = ?1, updated_at_ms = ?2 WHERE id = ?3",
            params![needs_review, now, game.id],
        )?;
    }
    let add = update.add_save_locations.unwrap_or_default();
    let mut remove = remove_locations.to_vec();
    remove.extend(
        update
            .remove_save_locations
            .into_iter()
            .flatten()
            .map(|p| p.as_str().to_owned()),
    );
    let added_by = match principal {
        Principal::Device(device) => Some(device.id),
        Principal::Admin => None,
    };
    let changes = locations::apply(&tx, game.id, &add, &remove, added_by, UnixMillis(now))?;
    if changes.any() {
        tx.execute(
            "UPDATE games SET updated_at_ms = ?1 WHERE id = ?2",
            params![now, game.id],
        )?;
    }
    let updated = tx.query_row(
        &format!("SELECT {GAME_COLUMNS} FROM games g WHERE g.id = ?1"),
        [game.id],
        game_from_row,
    )?;
    let summary = game_summary(&tx, &updated)?;
    tx.commit()?;
    Ok((summary, changes))
}

pub(crate) const SNAPSHOT_COLUMNS: &str = "s.id, s.seq, s.parent, s.device_id, d.name, s.created_at_ms, s.captured_at_ms, \
     s.reason, s.file_count, s.total_size, s.manifest_sha256, s.pinned, s.label";
pub(crate) const SNAPSHOT_FROM: &str =
    "FROM snapshots s LEFT JOIN devices d ON d.id = s.device_id AND d.revoked_at_ms IS NULL";

pub(crate) fn snapshot_from_row(row: &Row<'_>, game: &GameKey) -> rusqlite::Result<SnapshotSummary> {
    let parent: Option<String> = row.get(2)?;
    let reason: String = row.get(7)?;
    Ok(SnapshotSummary {
        id: parse_col(row, 0)?,
        game: game.clone(),
        seq: to_u64(row.get(1)?),
        parent: parent.and_then(|text| text.parse().ok()),
        device: parse_col(row, 3)?,
        device_name: row.get(4)?,
        created_at_ms: UnixMillis(row.get(5)?),
        captured_at_ms: UnixMillis(row.get(6)?),
        reason: enum_from_text(&reason)?,
        file_count: to_u64(row.get(8)?),
        total_size: to_u64(row.get(9)?),
        manifest_sha256: parse_col(row, 10)?,
        pinned: row.get(11)?,
        label: row.get(12)?,
    })
}

pub fn snapshot_summary(
    conn: &Connection,
    game: &GameRow,
    id: &SnapshotId,
) -> rusqlite::Result<Option<SnapshotSummary>> {
    conn.query_row(
        &format!(
            "SELECT {SNAPSHOT_COLUMNS} {SNAPSHOT_FROM} WHERE s.game_id = ?1 AND s.id = ?2 AND s.deleted_at_ms IS NULL"
        ),
        params![game.id, id.to_string()],
        |row| snapshot_from_row(row, &game.key),
    )
    .optional()
}

pub fn list_snapshots(
    conn: &Connection,
    game: &GameRow,
    limit: u32,
    before_seq: Option<u64>,
) -> rusqlite::Result<Vec<SnapshotSummary>> {
    let mut statement = conn.prepare(&format!(
        "SELECT {SNAPSHOT_COLUMNS} {SNAPSHOT_FROM} WHERE s.game_id = ?1 AND s.seq < ?2 AND s.deleted_at_ms IS NULL \
         ORDER BY s.seq DESC LIMIT ?3"
    ))?;
    let before = before_seq.map_or(i64::MAX, to_i64);
    statement
        .query_map(params![game.id, before, limit], |row| snapshot_from_row(row, &game.key))?
        .collect()
}

pub fn pinned_by_text(principal: Principal) -> String {
    match principal {
        Principal::Admin => "admin".into(),
        Principal::Device(device) => device.id.to_string(),
    }
}

pub fn update_snapshot(
    conn: &Connection,
    game: &GameRow,
    id: &SnapshotId,
    principal: Principal,
    update: &UpdateSnapshotRequest,
) -> ApiResult<SnapshotSummary> {
    let Some(current) = snapshot_summary(conn, game, id)? else {
        return Err(ApiError::not_found("version inconnue"));
    };
    match update.pinned {
        Some(true) if !current.pinned => {
            conn.execute(
                "UPDATE snapshots SET pinned = 1, pinned_by = ?1 WHERE id = ?2",
                params![pinned_by_text(principal), id.to_string()],
            )?;
        }
        Some(false) if current.pinned => {
            if let Principal::Device(device) = principal {
                let pinned_by: Option<String> = conn.query_row(
                    "SELECT pinned_by FROM snapshots WHERE id = ?1",
                    [id.to_string()],
                    |row| row.get(0),
                )?;
                if pinned_by.as_deref() != Some(device.id.to_string().as_str()) {
                    return Err(ApiError::forbidden(
                        "seul l'appareil qui l'a épinglée, ou l'interface web, peut désépingler cette version",
                    ));
                }
            }
            conn.execute(
                "UPDATE snapshots SET pinned = 0, pinned_by = NULL WHERE id = ?1",
                [id.to_string()],
            )?;
        }
        _ => {}
    }
    if let Some(label) = &update.label {
        let label = label.trim();
        let label = if label.is_empty() {
            None
        } else {
            Some(clean_display_name(label).ok_or_else(|| ApiError::bad_request("étiquette invalide"))?)
        };
        conn.execute(
            "UPDATE snapshots SET label = ?1 WHERE id = ?2",
            params![label, id.to_string()],
        )?;
    }
    snapshot_summary(conn, game, id)?.ok_or_else(|| ApiError::not_found("version inconnue"))
}

pub fn validate_commit(request: &CreateSnapshotRequest) -> ApiResult<()> {
    if request.reason == SnapshotReason::Unknown {
        return Err(ApiError::new(
            api::ErrorCode::InvalidManifest,
            "motif de version inconnu",
        ));
    }
    validate_entries(&request.entries).map_err(|e| ApiError::new(api::ErrorCode::InvalidManifest, e.to_string()))?;
    for entry in request
        .entries
        .iter()
        .filter(|e| *e.path.root() == RootToken::WinRegistry)
    {
        RegistryKeyPath::from_logical(&entry.path)
            .map_err(|e| ApiError::new(api::ErrorCode::InvalidPath, format!("{} : {e}", entry.path)))?;
    }
    if let Some(name) = &request.game_name
        && clean_display_name(name).is_none()
    {
        return Err(ApiError::new(api::ErrorCode::InvalidManifest, "nom de jeu invalide"));
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct Committed {
    pub response: CreateSnapshotResponse,
    pub game_name: String,
    pub head_changed: bool,
    pub review_changed: bool,
    pub conflict: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitDecision {
    HeadMoved,
    Accept { becomes_head: bool, marks_review: bool },
}

/// Une copie avant restauration ne masque pas la dernière partie : tête seulement si son parent l'était.
pub fn decide(reason: SnapshotReason, parent: Option<SnapshotId>, head: Option<SnapshotId>) -> CommitDecision {
    let parent_is_head = head.is_none() || parent == head;
    match reason {
        SnapshotReason::Auto | SnapshotReason::Manual if !parent_is_head => CommitDecision::HeadMoved,
        SnapshotReason::Auto | SnapshotReason::Manual => CommitDecision::Accept {
            becomes_head: true,
            marks_review: false,
        },
        SnapshotReason::Conflict => CommitDecision::Accept {
            becomes_head: true,
            marks_review: true,
        },
        SnapshotReason::PreRestore | SnapshotReason::Unknown => CommitDecision::Accept {
            becomes_head: parent_is_head,
            marks_review: false,
        },
    }
}

/// Manifeste écrit en blob avant la validation : un échec laisse au pire un orphelin, supprimé par le ménage.
pub fn commit_snapshot(
    conn: &mut Connection,
    blobs: &BlobStore,
    user_id: i64,
    device: DeviceId,
    key: &GameKey,
    request: CreateSnapshotRequest,
) -> ApiResult<Committed> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let mut sizes: BTreeMap<Sha256, u64> = BTreeMap::new();
    for entry in &request.entries {
        sizes.insert(entry.sha256, entry.size);
    }
    let mut missing = Vec::new();
    {
        let mut statement = tx.prepare_cached("SELECT size FROM blobs WHERE sha256 = ?1")?;
        for entry in &request.entries {
            let stored: Option<i64> = statement
                .query_row([entry.sha256.to_hex()], |row| row.get(0))
                .optional()?;
            match stored {
                None => {
                    if !missing.contains(&entry.sha256) {
                        missing.push(entry.sha256);
                    }
                }
                Some(size) if to_u64(size) != entry.size => {
                    return Err(ApiError::new(
                        api::ErrorCode::InvalidManifest,
                        format!(
                            "{} : taille annoncée {} ≠ {} octets reçus",
                            entry.path, entry.size, size
                        ),
                    ));
                }
                Some(_) => {}
            }
        }
    }
    if !missing.is_empty() {
        return Err(ApiError::missing_blobs(missing));
    }

    let game = match find_game(&tx, user_id, key)? {
        Some(game) => game,
        None => {
            let name = request
                .game_name
                .as_deref()
                .and_then(clean_display_name)
                .unwrap_or_else(|| key.to_string());
            create_game(&tx, user_id, key, &name)?
        }
    };
    let (becomes_head, marks_review) = match decide(request.reason, request.parent, game.head) {
        CommitDecision::HeadMoved => {
            let head = game
                .head
                .and_then(|id| snapshot_summary(&tx, &game, &id).transpose())
                .transpose()?
                .ok_or_else(|| ApiError::internal("commit", "tête introuvable"))?;
            return Err(ApiError::head_moved(head));
        }
        CommitDecision::Accept {
            becomes_head,
            marks_review,
        } => (becomes_head, marks_review),
    };

    let now = UnixMillis::now();
    let mut manifest = SnapshotManifest {
        format_version: MANIFEST_FORMAT_VERSION,
        id: SnapshotId::generate(),
        game: game.key.clone(),
        seq: game.next_seq,
        parent: request.parent,
        device,
        created_at_ms: now,
        captured_at_ms: request.captured_at_ms,
        reason: request.reason,
        entries: request.entries,
    };
    manifest.canonicalize();
    let bytes = manifest
        .to_canonical_json()
        .map_err(|e| ApiError::new(api::ErrorCode::InvalidManifest, e.to_string()))?;
    let (manifest_hash, stored) = blobs.write_bytes(&bytes).map_err(|e| match e {
        BlobWriteError::Io(e) => ApiError::io("écriture du manifeste", &e),
        other => ApiError::internal("écriture du manifeste", other),
    })?;
    insert_blob(&tx, &manifest_hash, stored)?;

    let conflict_with = (marks_review && becomes_head)
        .then_some(game.head)
        .flatten()
        .map(|id| id.to_string());
    tx.execute(
        "INSERT INTO snapshots (id, game_id, seq, parent, device_id, created_at_ms, captured_at_ms, reason, \
         file_count, total_size, manifest_sha256, conflict_with) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            manifest.id.to_string(),
            game.id,
            to_i64(manifest.seq),
            manifest.parent.map(|p| p.to_string()),
            device.to_string(),
            now.0,
            manifest.captured_at_ms.0,
            enum_to_text(&manifest.reason),
            to_i64(manifest.file_count() as u64),
            to_i64(manifest.total_size()),
            manifest_hash.to_hex(),
            conflict_with,
        ],
    )?;
    {
        let mut statement =
            tx.prepare_cached("INSERT OR IGNORE INTO snapshot_blobs (snapshot_id, sha256) VALUES (?1, ?2)")?;
        let id = manifest.id.to_string();
        for hash in sizes.keys().chain(std::iter::once(&manifest_hash)) {
            statement.execute(params![id, hash.to_hex()])?;
        }
    }
    let head = if becomes_head { Some(manifest.id) } else { game.head };
    let needs_review = game.needs_review || marks_review;
    tx.execute(
        "UPDATE games SET next_seq = ?1, head_snapshot_id = ?2, needs_review = ?3, updated_at_ms = ?4 WHERE id = ?5",
        params![
            to_i64(manifest.seq + 1),
            head.map(|h| h.to_string()),
            needs_review,
            now.0,
            game.id
        ],
    )?;
    retention::apply_after_upload(&tx, game.id, now)?;
    let snapshot = snapshot_summary(&tx, &game, &manifest.id)?
        .ok_or_else(|| ApiError::internal("commit", "version introuvable après insertion"))?;
    tx.commit()?;
    tracing::info!(
        "version n° {} de {} enregistrée ({} fichier(s), {:?}{})",
        manifest.seq,
        game.key,
        manifest.file_count(),
        manifest.reason,
        if becomes_head { "" } else { ", pas la version actuelle" }
    );
    Ok(Committed {
        response: CreateSnapshotResponse {
            snapshot,
            head: head.unwrap_or(manifest.id),
            needs_review,
        },
        game_name: game.name,
        head_changed: becomes_head,
        review_changed: needs_review != game.needs_review,
        conflict: marks_review,
    })
}

pub fn insert_blob(conn: &Connection, hash: &Sha256, stored: StoredBlob) -> rusqlite::Result<bool> {
    let now = UnixMillis::now().0;
    let inserted = conn.execute(
        "INSERT INTO blobs (sha256, size, stored_size, created_at_ms, touched_at_ms) VALUES (?1, ?2, ?3, ?4, ?4) \
         ON CONFLICT (sha256) DO UPDATE SET touched_at_ms = excluded.touched_at_ms",
        params![hash.to_hex(), to_i64(stored.size), to_i64(stored.stored_size), now],
    )?;
    Ok(inserted > 0)
}

pub fn blob_size(conn: &Connection, hash: &Sha256) -> rusqlite::Result<Option<u64>> {
    Ok(conn
        .query_row("SELECT size FROM blobs WHERE sha256 = ?1", [hash.to_hex()], |row| {
            row.get::<_, i64>(0)
        })
        .optional()?
        .map(to_u64))
}

/// Les présents sont « touchés » : le ménage les épargne le temps que l'appareil fasse son commit.
pub fn missing_blobs(conn: &mut Connection, hashes: &[Sha256]) -> rusqlite::Result<Vec<Sha256>> {
    let tx = conn.transaction()?;
    let now = UnixMillis::now().0;
    let mut missing = Vec::new();
    let mut seen = HashSet::new();
    {
        let mut touch = tx.prepare_cached("UPDATE blobs SET touched_at_ms = ?1 WHERE sha256 = ?2")?;
        for hash in hashes {
            if !seen.insert(*hash) {
                continue;
            }
            if touch.execute(params![now, hash.to_hex()])? == 0 {
                missing.push(*hash);
            }
        }
    }
    tx.commit()?;
    Ok(missing)
}

pub fn list_devices(conn: &Connection, user_id: i64, current: Option<DeviceId>) -> rusqlite::Result<Vec<DeviceInfo>> {
    let mut statement = conn.prepare(
        "SELECT id, name, platform, app_version, paired_at_ms, last_seen_at_ms FROM devices \
         WHERE user_id = ?1 AND revoked_at_ms IS NULL AND token_hash IS NOT NULL ORDER BY paired_at_ms, id",
    )?;
    statement
        .query_map([user_id], |row| {
            let id: DeviceId = parse_col(row, 0)?;
            let platform: String = row.get(2)?;
            Ok(DeviceInfo {
                id,
                name: row.get(1)?,
                platform: enum_from_text::<Platform>(&platform)?,
                app_version: row.get(3)?,
                paired_at_ms: UnixMillis(row.get(4)?),
                last_seen_at_ms: row.get::<_, Option<i64>>(5)?.map(UnixMillis),
                is_current: Some(id) == current,
            })
        })?
        .collect()
}

pub fn revoke_device(conn: &Connection, user_id: i64, id: &DeviceId) -> rusqlite::Result<bool> {
    let changed = conn.execute(
        "UPDATE devices SET revoked_at_ms = ?1, token_hash = NULL \
         WHERE id = ?2 AND user_id = ?3 AND revoked_at_ms IS NULL AND token_hash IS NOT NULL",
        params![UnixMillis::now().0, id.to_string(), user_id],
    )?;
    Ok(changed > 0)
}

/// Évite les échecs « base verrouillée » en cours de transaction.
pub fn immediate(conn: &mut Connection) -> rusqlite::Result<Transaction<'_>> {
    conn.transaction_with_behavior(TransactionBehavior::Immediate)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u8) -> SnapshotId {
        format!("019ad2a4-6c00-7000-8000-0000000000{n:02}").parse().unwrap()
    }

    #[test]
    fn commit_rules() {
        use CommitDecision::*;
        use SnapshotReason::*;
        let accept = |becomes_head, marks_review| Accept {
            becomes_head,
            marks_review,
        };
        assert_eq!(decide(Auto, None, None), accept(true, false));
        assert_eq!(decide(Manual, Some(id(9)), None), accept(true, false));
        assert_eq!(decide(Auto, Some(id(1)), Some(id(1))), accept(true, false));
        assert_eq!(decide(Auto, Some(id(1)), Some(id(2))), HeadMoved);
        assert_eq!(decide(Manual, None, Some(id(2))), HeadMoved);
        assert_eq!(decide(Conflict, Some(id(1)), Some(id(2))), accept(true, true));
        assert_eq!(decide(PreRestore, Some(id(1)), Some(id(2))), accept(false, false));
        assert_eq!(decide(PreRestore, Some(id(2)), Some(id(2))), accept(true, false));
    }

    #[test]
    fn display_names() {
        assert_eq!(clean_display_name("  Celeste "), Some("Celeste".into()));
        assert_eq!(clean_display_name(""), None);
        assert_eq!(clean_display_name("a\nb"), None);
        assert_eq!(clean_display_name(&"x".repeat(201)), None);
    }

    #[test]
    fn enums_as_text() {
        assert_eq!(enum_to_text(&SnapshotReason::PreRestore), "pre_restore");
        assert_eq!(enum_from_text::<Platform>("steamos").unwrap(), Platform::SteamOs);
        assert_eq!(enum_from_text::<Platform>("plan9").unwrap(), Platform::Unknown);
    }
}
