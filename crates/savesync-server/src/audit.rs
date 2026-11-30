use rusqlite::{Connection, params};
use savesync_core::ids::DeviceId;
use savesync_core::time::UnixMillis;
use serde::{Deserialize, Serialize};

use crate::auth::Principal;

const MAX_ENTRIES: i64 = 20_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Actor {
    Admin,
    Device(DeviceId),
    System,
}

impl Actor {
    fn as_text(&self) -> String {
        match self {
            Self::Admin => "admin".into(),
            Self::System => "system".into(),
            Self::Device(id) => format!("device:{id}"),
        }
    }
}

impl From<Principal> for Actor {
    fn from(principal: Principal) -> Self {
        match principal {
            Principal::Admin => Self::Admin,
            Principal::Device(device) => Self::Device(device.id),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntry {
    pub id: i64,
    pub at_ms: i64,
    pub actor: String,
    pub device_name: Option<String>,
    pub action: String,
    pub target: Option<String>,
    pub detail: Option<String>,
}

/// Jamais de secret dans `target` ni `detail` : le journal est affiché tel quel dans l'interface.
pub fn record(
    conn: &Connection,
    actor: Actor,
    action: &str,
    target: Option<&str>,
    detail: Option<&str>,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO audit_log (at_ms, actor, action, target, detail) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![UnixMillis::now().0, actor.as_text(), action, target, detail],
    )?;
    Ok(())
}

pub fn list(conn: &Connection, before_id: Option<i64>, limit: u32) -> rusqlite::Result<Vec<AuditEntry>> {
    let mut statement = conn.prepare(
        "SELECT a.id, a.at_ms, a.actor, d.name, a.action, a.target, a.detail FROM audit_log a \
         LEFT JOIN devices d ON a.actor = 'device:' || d.id \
         WHERE a.id < ?1 ORDER BY a.id DESC LIMIT ?2",
    )?;
    statement
        .query_map(params![before_id.unwrap_or(i64::MAX), limit], |row| {
            let actor: String = row.get(2)?;
            Ok(AuditEntry {
                id: row.get(0)?,
                at_ms: row.get(1)?,
                actor: if actor.starts_with("device:") {
                    "device".into()
                } else {
                    actor
                },
                device_name: row.get(3)?,
                action: row.get(4)?,
                target: row.get(5)?,
                detail: row.get(6)?,
            })
        })?
        .collect()
}

/// N'écrit rien tant que le journal est sous sa taille maximale.
pub fn rotate(conn: &Connection) -> rusqlite::Result<usize> {
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM audit_log", [], |row| row.get(0))?;
    if count <= MAX_ENTRIES {
        return Ok(0);
    }
    conn.execute(
        "DELETE FROM audit_log WHERE id <= (SELECT id FROM audit_log ORDER BY id DESC LIMIT 1 OFFSET ?1)",
        [MAX_ENTRIES],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    #[test]
    fn records_lists_and_rotates() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("db.sqlite")).unwrap();
        db.call_blocking(|conn| {
            let device = DeviceId::generate();
            conn.execute(
                "INSERT INTO devices (id, user_id, name, platform, app_version, paired_at_ms) \
                 VALUES (?1, 1, 'Deck', 'steamos', '0.1.0', 0)",
                [device.to_string()],
            )
            .unwrap();
            record(conn, Actor::Admin, "admin_login", None, None).unwrap();
            record(conn, Actor::Device(device), "pairing_approved", Some("PC"), None).unwrap();
            let entries = list(conn, None, 10).unwrap();
            assert_eq!(entries.len(), 2);
            assert_eq!(entries[0].actor, "device");
            assert_eq!(entries[0].device_name.as_deref(), Some("Deck"));
            assert_eq!(entries[1].action, "admin_login");
            assert_eq!(list(conn, Some(entries[0].id), 10).unwrap().len(), 1);
            assert_eq!(rotate(conn).unwrap(), 0);
            let tx = conn.transaction().unwrap();
            for _ in 0..MAX_ENTRIES {
                record(&tx, Actor::System, "x", None, None).unwrap();
            }
            tx.commit().unwrap();
            assert_eq!(rotate(conn).unwrap(), 2);
            let count: i64 = conn
                .query_row("SELECT COUNT(*) FROM audit_log", [], |r| r.get(0))
                .unwrap();
            assert_eq!(count, MAX_ENTRIES);
        });
    }
}
