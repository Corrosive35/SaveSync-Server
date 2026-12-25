use rusqlite::{Connection, OptionalExtension, params};
use savesync_core::GameKey;
use savesync_core::api::SnapshotSummary;
use savesync_core::ids::SnapshotId;
use savesync_core::snapshot::SnapshotReason;
use savesync_core::time::UnixMillis;
use serde::{Deserialize, Serialize};

use crate::error::{ApiError, ApiResult};
use crate::locations;
use crate::repo::{self, GameRow, aliases_of, enum_from_text, immediate, parse_col, to_u64};

pub const TRASH_DAYS: i64 = 30;
const TRASH_TTL_MS: i64 = TRASH_DAYS * 86_400_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrashedGame {
    pub id: i64,
    pub key: String,
    pub name: String,
    pub deleted_at_ms: i64,
    pub expires_at_ms: i64,
    pub snapshot_count: u64,
    pub total_size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrashedSnapshot {
    pub id: SnapshotId,
    pub game_key: GameKey,
    pub game_name: String,
    pub seq: u64,
    pub created_at_ms: i64,
    pub deleted_at_ms: i64,
    pub expires_at_ms: i64,
    pub device_name: Option<String>,
    pub reason: SnapshotReason,
    pub file_count: u64,
    pub total_size: u64,
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trash {
    pub days: i64,
    pub games: Vec<TrashedGame>,
    pub snapshots: Vec<TrashedSnapshot>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PurgeReport {
    pub games: usize,
    pub snapshots: usize,
}

pub fn trash_snapshot(
    conn: &Connection,
    game: &GameRow,
    id: &SnapshotId,
    now: UnixMillis,
) -> ApiResult<SnapshotSummary> {
    let summary = repo::snapshot_summary(conn, game, id)?.ok_or_else(|| ApiError::not_found("version inconnue"))?;
    if game.head == Some(*id) {
        return Err(ApiError::bad_request(
            "la version actuelle ne peut pas être supprimée : supprimez le jeu entier, ou attendez une version plus \
             récente",
        ));
    }
    conn.execute(
        "UPDATE snapshots SET deleted_at_ms = ?1 WHERE id = ?2",
        params![now.0, id.to_string()],
    )?;
    Ok(summary)
}

/// Le jeu quitte l'espace des clés : un appareil qui renvoie cette clé crée un nouveau jeu.
pub fn trash_game(conn: &Connection, game: &GameRow, now: UnixMillis) -> ApiResult<()> {
    let aliases: Vec<String> = aliases_of(conn, game.id)?.into_iter().collect();
    let aliases = serde_json::to_string(&aliases).map_err(|e| ApiError::internal("corbeille", e))?;
    let placeholder = format!("custom:{}", uuid::Uuid::new_v4());
    conn.execute(
        "UPDATE games SET deleted_at_ms = ?1, trashed_key = key, trashed_aliases = ?2, key = ?3 WHERE id = ?4",
        params![now.0, aliases, placeholder, game.id],
    )?;
    conn.execute("DELETE FROM game_aliases WHERE game_id = ?1", [game.id])?;
    Ok(())
}

pub fn list(conn: &Connection) -> rusqlite::Result<Trash> {
    let games = {
        let mut statement = conn.prepare(
            "SELECT g.id, g.trashed_key, g.name, g.deleted_at_ms, \
             (SELECT COUNT(*) FROM snapshots s WHERE s.game_id = g.id AND s.deleted_at_ms IS NULL), \
             (SELECT COALESCE(SUM(total_size), 0) FROM snapshots s WHERE s.game_id = g.id AND s.deleted_at_ms IS NULL) \
             FROM games g WHERE g.deleted_at_ms IS NOT NULL ORDER BY g.deleted_at_ms DESC",
        )?;
        statement
            .query_map([], |row| {
                let deleted_at_ms: i64 = row.get(3)?;
                Ok(TrashedGame {
                    id: row.get(0)?,
                    key: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    name: row.get(2)?,
                    deleted_at_ms,
                    expires_at_ms: deleted_at_ms + TRASH_TTL_MS,
                    snapshot_count: to_u64(row.get(4)?),
                    total_size: to_u64(row.get(5)?),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let snapshots = {
        let mut statement = conn.prepare(
            "SELECT s.id, g.key, g.name, s.seq, s.created_at_ms, s.deleted_at_ms, d.name, s.reason, s.file_count, \
             s.total_size, s.label FROM snapshots s JOIN games g ON g.id = s.game_id \
             LEFT JOIN devices d ON d.id = s.device_id AND d.revoked_at_ms IS NULL \
             WHERE s.deleted_at_ms IS NOT NULL AND g.deleted_at_ms IS NULL ORDER BY s.deleted_at_ms DESC, s.seq DESC",
        )?;
        statement
            .query_map([], |row| {
                let deleted_at_ms: i64 = row.get(5)?;
                let reason: String = row.get(7)?;
                Ok(TrashedSnapshot {
                    id: parse_col(row, 0)?,
                    game_key: parse_col(row, 1)?,
                    game_name: row.get(2)?,
                    seq: to_u64(row.get(3)?),
                    created_at_ms: row.get(4)?,
                    deleted_at_ms,
                    expires_at_ms: deleted_at_ms + TRASH_TTL_MS,
                    device_name: row.get(6)?,
                    reason: enum_from_text(&reason)?,
                    file_count: to_u64(row.get(8)?),
                    total_size: to_u64(row.get(9)?),
                    label: row.get(10)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    Ok(Trash {
        days: TRASH_DAYS,
        games,
        snapshots,
    })
}

/// Épinglée au passage : sinon la rétention la supprimerait aussitôt, cette fois sans corbeille.
pub fn restore_snapshot(conn: &Connection, user_id: i64, id: &SnapshotId) -> ApiResult<(GameKey, u64)> {
    let found: Option<(String, i64)> = conn
        .query_row(
            "SELECT g.key, s.seq FROM snapshots s JOIN games g ON g.id = s.game_id \
             WHERE s.id = ?1 AND g.user_id = ?2 AND s.deleted_at_ms IS NOT NULL AND g.deleted_at_ms IS NULL",
            params![id.to_string(), user_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (key, seq) = found.ok_or_else(|| ApiError::not_found("version absente de la corbeille"))?;
    conn.execute(
        "UPDATE snapshots SET deleted_at_ms = NULL, pinned = 1, \
         pinned_by = CASE WHEN pinned = 1 THEN pinned_by ELSE 'admin' END WHERE id = ?1",
        [id.to_string()],
    )?;
    let key = key.parse().map_err(|e| ApiError::internal("corbeille", e))?;
    Ok((key, to_u64(seq)))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoredGame {
    pub key: GameKey,
    /// La clé avait été reprise par un nouveau jeu : les versions restaurées l'ont rejoint.
    pub merged: bool,
}

pub fn restore_game(conn: &Connection, user_id: i64, game_id: i64) -> ApiResult<RestoredGame> {
    let found: Option<(Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT trashed_key, trashed_aliases FROM games WHERE id = ?1 AND user_id = ?2 AND deleted_at_ms IS NOT NULL",
            params![game_id, user_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (Some(original), aliases) = found.ok_or_else(|| ApiError::not_found("jeu absent de la corbeille"))? else {
        return Err(ApiError::internal("corbeille", "clé d'origine absente"));
    };
    let original: GameKey = original.parse().map_err(|e| ApiError::internal("corbeille", e))?;
    let aliases: Vec<String> = aliases
        .as_deref()
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or_default();
    conn.execute(
        "UPDATE games SET deleted_at_ms = NULL, trashed_key = NULL, trashed_aliases = NULL WHERE id = ?1",
        [game_id],
    )?;
    let restored = load_game(conn, game_id)?;
    let (target, merged) = match repo::find_game(conn, user_id, &original)? {
        Some(holder) if holder.id != game_id => {
            merge_games(conn, user_id, &restored, &holder, false)?;
            (holder, true)
        }
        _ => {
            conn.execute(
                "UPDATE games SET key = ?1 WHERE id = ?2",
                params![original.to_string(), game_id],
            )?;
            (load_game(conn, game_id)?, false)
        }
    };
    for alias in aliases {
        add_alias_if_free(conn, user_id, target.id, &target.key, &alias)?;
    }
    Ok(RestoredGame {
        key: target.key,
        merged,
    })
}

fn load_game(conn: &Connection, id: i64) -> rusqlite::Result<GameRow> {
    conn.query_row(
        &format!("SELECT {} FROM games g WHERE g.id = ?1", repo::GAME_COLUMNS),
        [id],
        repo::game_from_row,
    )
}

fn add_alias_if_free(
    conn: &Connection,
    user_id: i64,
    game_id: i64,
    key: &GameKey,
    alias: &str,
) -> rusqlite::Result<()> {
    if alias == key.to_string() || alias.parse::<GameKey>().is_err() {
        return Ok(());
    }
    let taken: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM games WHERE user_id = ?1 AND key = ?2) \
         OR EXISTS (SELECT 1 FROM game_aliases WHERE user_id = ?1 AND alias = ?2)",
        params![user_id, alias],
        |row| row.get(0),
    )?;
    if !taken {
        conn.execute(
            "INSERT INTO game_aliases (user_id, alias, game_id) VALUES (?1, ?2, ?3)",
            params![user_id, alias, game_id],
        )?;
    }
    Ok(())
}

struct SeqRow {
    rowid: i64,
    created_at_ms: i64,
}

fn seq_rows(conn: &Connection, game_id: i64) -> rusqlite::Result<Vec<SeqRow>> {
    let mut statement =
        conn.prepare_cached("SELECT rowid, created_at_ms FROM snapshots WHERE game_id = ?1 ORDER BY seq")?;
    statement
        .query_map([game_id], |row| {
            Ok(SeqRow {
                rowid: row.get(0)?,
                created_at_ms: row.get(1)?,
            })
        })?
        .collect()
}

/// Chaque historique garde son ordre ; entrelacés par date, puis par ordre d'insertion à la même milliseconde.
fn interleave(target: Vec<SeqRow>, source: Vec<SeqRow>) -> Vec<SeqRow> {
    let mut merged = Vec::with_capacity(target.len() + source.len());
    let mut target = target.into_iter().peekable();
    let mut source = source.into_iter().peekable();
    loop {
        let take_target = match (target.peek(), source.peek()) {
            (Some(t), Some(s)) => (t.created_at_ms, t.rowid) <= (s.created_at_ms, s.rowid),
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => break,
        };
        merged.extend(if take_target { target.next() } else { source.next() });
    }
    merged
}

/// Les manifestes, immuables, gardent l'ancienne clé et l'ancien `seq` : l'app identifie une version par son `id`.
pub fn merge_games(
    conn: &Connection,
    user_id: i64,
    source: &GameRow,
    target: &GameRow,
    alias_source_key: bool,
) -> ApiResult<()> {
    if source.id == target.id {
        return Err(ApiError::bad_request("un jeu ne peut pas être fusionné avec lui-même"));
    }
    let source_aliases = aliases_of(conn, source.id)?;
    let merged = interleave(seq_rows(conn, target.id)?, seq_rows(conn, source.id)?);
    conn.execute(
        "UPDATE snapshots SET seq = -rowid WHERE game_id IN (?1, ?2)",
        params![target.id, source.id],
    )?;
    let mut next = 1i64;
    {
        let mut statement = conn.prepare_cached("UPDATE snapshots SET game_id = ?1, seq = ?2 WHERE rowid = ?3")?;
        for row in &merged {
            statement.execute(params![target.id, next, row.rowid])?;
            next += 1;
        }
    }
    if let (Some(_), Some(other)) = (target.head, source.head) {
        // Devenue une version ordinaire, elle serait à la merci de la rétention dès le prochain envoi.
        conn.execute(
            "UPDATE snapshots SET pinned = 1, pinned_by = 'admin' WHERE id = ?1 AND pinned = 0",
            [other.to_string()],
        )?;
    }
    let head = target.head.or(source.head).map(|id| id.to_string());
    conn.execute(
        "UPDATE games SET next_seq = ?1, head_snapshot_id = ?2, needs_review = ?3, updated_at_ms = ?4 WHERE id = ?5",
        params![
            next,
            head,
            target.needs_review || source.needs_review,
            UnixMillis::now().0,
            target.id
        ],
    )?;
    locations::merge_into(conn, source.id, target.id)?;
    conn.execute("DELETE FROM games WHERE id = ?1", [source.id])?;
    let source_key = alias_source_key.then(|| source.key.to_string());
    for alias in source_key.iter().chain(&source_aliases) {
        add_alias_if_free(conn, user_id, target.id, &target.key, alias)?;
    }
    Ok(())
}

/// N'écrit rien s'il n'y a rien d'expiré : les disques peuvent dormir.
pub fn purge_expired(conn: &mut Connection, now: UnixMillis) -> rusqlite::Result<PurgeReport> {
    let cutoff = now.0 - TRASH_TTL_MS;
    let (games, snapshots): (i64, i64) = conn.query_row(
        "SELECT (SELECT COUNT(*) FROM games WHERE deleted_at_ms <= ?1), \
                (SELECT COUNT(*) FROM snapshots WHERE deleted_at_ms <= ?1)",
        [cutoff],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if games + snapshots == 0 {
        return Ok(PurgeReport::default());
    }
    let tx = immediate(conn)?;
    let mut report = PurgeReport::default();
    let expired_games: Vec<i64> = {
        let mut statement = tx.prepare("SELECT id FROM games WHERE deleted_at_ms <= ?1")?;
        statement
            .query_map([cutoff], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    for id in expired_games {
        report.snapshots += delete_game_rows(&tx, id)?;
        report.games += 1;
    }
    report.snapshots += tx.execute("DELETE FROM snapshots WHERE deleted_at_ms <= ?1", [cutoff])?;
    tx.commit()?;
    Ok(report)
}

fn delete_game_rows(conn: &Connection, game_id: i64) -> rusqlite::Result<usize> {
    let snapshots = conn.execute("DELETE FROM snapshots WHERE game_id = ?1", [game_id])?;
    conn.execute("DELETE FROM games WHERE id = ?1", [game_id])?;
    Ok(snapshots)
}

pub fn purge_game(conn: &Connection, user_id: i64, game_id: i64) -> ApiResult<String> {
    let name: Option<String> = conn
        .query_row(
            "SELECT name FROM games WHERE id = ?1 AND user_id = ?2 AND deleted_at_ms IS NOT NULL",
            params![game_id, user_id],
            |row| row.get(0),
        )
        .optional()?;
    let name = name.ok_or_else(|| ApiError::not_found("jeu absent de la corbeille"))?;
    delete_game_rows(conn, game_id)?;
    Ok(name)
}

pub fn purge_snapshot(conn: &Connection, user_id: i64, id: &SnapshotId) -> ApiResult<(GameKey, u64)> {
    let found: Option<(String, i64)> = conn
        .query_row(
            "SELECT g.key, s.seq FROM snapshots s JOIN games g ON g.id = s.game_id \
             WHERE s.id = ?1 AND g.user_id = ?2 AND s.deleted_at_ms IS NOT NULL",
            params![id.to_string(), user_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (key, seq) = found.ok_or_else(|| ApiError::not_found("version absente de la corbeille"))?;
    conn.execute("DELETE FROM snapshots WHERE id = ?1", [id.to_string()])?;
    Ok((
        key.parse().map_err(|e| ApiError::internal("corbeille", e))?,
        to_u64(seq),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(rowid: i64, created_at_ms: i64) -> SeqRow {
        SeqRow { rowid, created_at_ms }
    }

    #[test]
    fn interleaves_by_date_and_keeps_each_order() {
        let target = vec![row(1, 10), row(2, 30), row(3, 25)];
        let source = vec![row(7, 5), row(8, 20), row(9, 40)];
        let order: Vec<i64> = interleave(target, source).iter().map(|r| r.rowid).collect();
        assert_eq!(order, vec![7, 1, 8, 2, 3, 9], "3 reste après 2 malgré sa date");
        assert!(interleave(Vec::new(), Vec::new()).is_empty());

        let same_ms = |target: Vec<SeqRow>, source: Vec<SeqRow>| -> Vec<i64> {
            interleave(target, source).iter().map(|r| r.rowid).collect()
        };
        assert_eq!(same_ms(vec![row(5, 10)], vec![row(4, 10), row(6, 10)]), [4, 5, 6]);
        assert_eq!(same_ms(vec![row(4, 10), row(6, 10)], vec![row(5, 10)]), [4, 5, 6]);
    }
}
