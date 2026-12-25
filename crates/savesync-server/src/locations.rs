use rusqlite::{Connection, OptionalExtension, params};
use savesync_core::api::ErrorCode;
use savesync_core::ids::DeviceId;
use savesync_core::save_location::MAX_SAVE_LOCATIONS;
use savesync_core::time::UnixMillis;
use savesync_core::{LocationSource, NewSaveLocation, SaveLocation, SaveLocationKind, SavePattern};
use serde::Serialize;

use crate::error::{ApiError, ApiResult};
use crate::repo::{enum_from_text, enum_to_text};

const ADMIN_CONFIRMER: &str = "admin";

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LocationChanges {
    pub added: usize,
    pub removed: usize,
}

impl LocationChanges {
    pub fn any(self) -> bool {
        self.added + self.removed > 0
    }
}

/// Ligne telle qu'en base, pour l'interface web : elle montre aussi ce qui n'est jamais servi aux appareils.
#[derive(Debug, Clone, Serialize)]
pub struct StoredLocation {
    pub pattern: String,
    pub kind: String,
    pub source: String,
    pub confirmed: bool,
    pub added_by: Option<String>,
    pub added_at_ms: i64,
    pub hidden: Option<&'static str>,
    #[serde(skip)]
    pub location: Option<SaveLocation>,
}

fn decode(stored: &mut StoredLocation) {
    let pattern = match SavePattern::parse(&stored.pattern) {
        Ok(pattern) if pattern.is_sensitive() => {
            stored.hidden = Some("sensitive");
            return;
        }
        Ok(pattern) => pattern,
        Err(_) => {
            stored.hidden = Some("invalid");
            return;
        }
    };
    let kind = enum_from_text::<SaveLocationKind>(&stored.kind).unwrap_or(SaveLocationKind::Unknown);
    let source = enum_from_text::<LocationSource>(&stored.source).unwrap_or(LocationSource::Unknown);
    if kind == SaveLocationKind::Unknown || source == LocationSource::Unknown {
        stored.hidden = Some("unknown");
        return;
    }
    stored.location = Some(SaveLocation {
        pattern,
        kind,
        source,
        confirmed: stored.confirmed,
        added_by: stored.added_by.as_deref().and_then(|id| id.parse().ok()),
        added_at_ms: UnixMillis(stored.added_at_ms),
    });
}

pub fn list_stored(conn: &Connection, game_id: i64) -> rusqlite::Result<Vec<StoredLocation>> {
    let mut statement = conn.prepare_cached(
        "SELECT pattern, kind, source, confirmed, added_by, added_at_ms FROM game_locations \
         WHERE game_id = ?1 ORDER BY pattern",
    )?;
    let mut rows = statement
        .query_map([game_id], |row| {
            Ok(StoredLocation {
                pattern: row.get(0)?,
                kind: row.get(1)?,
                source: row.get(2)?,
                confirmed: row.get(3)?,
                added_by: row.get(4)?,
                added_at_ms: row.get(5)?,
                hidden: None,
                location: None,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.iter_mut().for_each(decode);
    Ok(rows)
}

/// Les règles s'appliquent aussi aux lignes déjà en base : une liste de refus élargie vaut pour le passé.
pub fn list(conn: &Connection, game_id: i64) -> rusqlite::Result<Vec<SaveLocation>> {
    Ok(list_stored(conn, game_id)?
        .into_iter()
        .filter_map(|stored| stored.location)
        .collect())
}

pub fn validate_new(location: &NewSaveLocation) -> ApiResult<()> {
    if location.pattern.is_sensitive() {
        return Err(ApiError::new(
            ErrorCode::InvalidPath,
            format!("emplacement refusé (fichiers sensibles) : {}", location.pattern),
        ));
    }
    if location.kind == SaveLocationKind::Unknown || location.source == LocationSource::Unknown {
        return Err(ApiError::bad_request(format!(
            "emplacement {} : type ou origine inconnus",
            location.pattern
        )));
    }
    Ok(())
}

/// Un ajout ne fait jamais repasser un motif confirmé à « à confirmer ».
fn upsert(
    conn: &Connection,
    game_id: i64,
    location: &NewSaveLocation,
    added_by: Option<DeviceId>,
    now: UnixMillis,
) -> rusqlite::Result<usize> {
    let existing: Option<(String, bool)> = conn
        .query_row(
            "SELECT kind, confirmed FROM game_locations WHERE game_id = ?1 AND pattern = ?2",
            params![game_id, location.pattern.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let new_kind = enum_to_text(&location.kind);
    let previous_kind = existing
        .filter(|(kind, confirmed)| !confirmed && location.confirmed && *kind != new_kind)
        .map(|(kind, _)| kind);
    let changed = conn.execute(
        "INSERT INTO game_locations (game_id, pattern, kind, source, confirmed, added_by, added_at_ms) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
         ON CONFLICT (game_id, pattern) DO UPDATE SET kind = excluded.kind, confirmed = 1 \
         WHERE game_locations.confirmed = 0 AND excluded.confirmed = 1",
        params![
            game_id,
            location.pattern.as_str(),
            new_kind,
            enum_to_text(&location.source),
            location.confirmed,
            added_by.map(|id| id.to_string()),
            now.0
        ],
    )?;
    if location.confirmed {
        let confirmer = added_by.map_or_else(|| ADMIN_CONFIRMER.to_owned(), |id| id.to_string());
        conn.execute(
            "INSERT OR IGNORE INTO game_location_confirmations (game_id, pattern, confirmer, previous_kind) \
             VALUES (?1, ?2, ?3, ?4)",
            params![game_id, location.pattern.as_str(), confirmer, previous_kind],
        )?;
    }
    Ok(changed)
}

fn visible_count(conn: &Connection, game_id: i64) -> rusqlite::Result<usize> {
    Ok(list(conn, game_id)?.len())
}

/// Retraits puis ajouts : retirer et ajouter le même motif le remplace. À appeler dans une transaction.
pub fn apply(
    conn: &Connection,
    game_id: i64,
    add: &[NewSaveLocation],
    remove: &[String],
    added_by: Option<DeviceId>,
    now: UnixMillis,
) -> ApiResult<LocationChanges> {
    for location in add {
        validate_new(location)?;
    }
    let before = visible_count(conn, game_id)?;
    let mut changes = LocationChanges::default();
    for text in remove {
        // Par égalité de texte, pour qu'un motif que ce serveur ne sait plus lire reste retirable.
        let normalized = SavePattern::parse(text).map(|p| p.as_str().to_owned());
        let normalized = normalized.as_deref().unwrap_or(text);
        changes.removed += conn.execute(
            "DELETE FROM game_locations WHERE game_id = ?1 AND pattern IN (?2, ?3)",
            params![game_id, text, normalized],
        )?;
    }
    for location in add {
        changes.added += upsert(conn, game_id, location, added_by, now)?;
    }
    // Une fusion peut dépasser la limite : seul un ajout qui fait grossir la liste est refusé.
    let after = visible_count(conn, game_id)?;
    if after > MAX_SAVE_LOCATIONS && after > before {
        return Err(ApiError::new(
            ErrorCode::TooManyLocations,
            format!("{MAX_SAVE_LOCATIONS} emplacements au plus par jeu"),
        ));
    }
    Ok(changes)
}

pub fn merge_into(conn: &Connection, source_id: i64, target_id: i64) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO game_locations (game_id, pattern, kind, source, confirmed, added_by, added_at_ms) \
         SELECT ?2, pattern, kind, source, confirmed, added_by, added_at_ms FROM game_locations WHERE game_id = ?1 \
         ON CONFLICT (game_id, pattern) DO UPDATE SET kind = excluded.kind, confirmed = 1 \
         WHERE game_locations.confirmed = 0 AND excluded.confirmed = 1",
        params![source_id, target_id],
    )?;
    conn.execute(
        "INSERT OR IGNORE INTO game_location_confirmations (game_id, pattern, confirmer, previous_kind) \
         SELECT ?2, pattern, confirmer, previous_kind FROM game_location_confirmations WHERE game_id = ?1",
        params![source_id, target_id],
    )?;
    Ok(())
}

/// Les motifs que seul cet appareil avait confirmés redeviennent « à confirmer », avec le type d'avant sa
/// confirmation. Renvoie leur nombre.
pub fn forget_device(conn: &Connection, device: &DeviceId) -> rusqlite::Result<usize> {
    let device = device.to_string();
    let unconfirmed = conn.execute(
        "UPDATE game_locations SET confirmed = 0, kind = COALESCE((SELECT c.previous_kind \
             FROM game_location_confirmations c WHERE c.game_id = game_locations.game_id \
             AND c.pattern = game_locations.pattern AND c.confirmer = ?1), kind) \
         WHERE confirmed = 1 \
         AND EXISTS (SELECT 1 FROM game_location_confirmations c WHERE c.game_id = game_locations.game_id \
             AND c.pattern = game_locations.pattern AND c.confirmer = ?1) \
         AND NOT EXISTS (SELECT 1 FROM game_location_confirmations c WHERE c.game_id = game_locations.game_id \
             AND c.pattern = game_locations.pattern AND c.confirmer <> ?1)",
        [&device],
    )?;
    conn.execute(
        "DELETE FROM game_location_confirmations WHERE confirmer = ?1",
        [&device],
    )?;
    Ok(unconfirmed)
}

pub fn insert_archived(conn: &Connection, game_id: i64, location: &SaveLocation) -> rusqlite::Result<()> {
    let checked = NewSaveLocation {
        pattern: location.pattern.clone(),
        kind: location.kind,
        source: location.source,
        confirmed: location.confirmed,
    };
    if validate_new(&checked).is_err() {
        return Ok(());
    }
    conn.execute(
        "INSERT OR IGNORE INTO game_locations (game_id, pattern, kind, source, confirmed, added_by, added_at_ms) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            game_id,
            location.pattern.as_str(),
            enum_to_text(&location.kind),
            enum_to_text(&location.source),
            location.confirmed,
            location.added_by.map(|id| id.to_string()),
            location.added_at_ms.0
        ],
    )?;
    Ok(())
}
