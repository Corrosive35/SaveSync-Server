use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};
use thiserror::Error;

use crate::error::{ApiError, ApiResult};

const MIGRATIONS: &[&str] = &[
    include_str!("migrations/0001_initial.sql"),
    include_str!("migrations/0002_v1.sql"),
    include_str!("migrations/0003_invitations.sql"),
    include_str!("migrations/0004_save_locations.sql"),
];

pub const SCHEMA_VERSION: usize = MIGRATIONS.len();

pub const DEFAULT_USER_ID: i64 = 1;

#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
    path: PathBuf,
}

#[derive(Debug, Error)]
pub enum DbError {
    #[error("base {path} : {source}")]
    Sqlite { path: PathBuf, source: rusqlite::Error },
    #[error("base {path} au schéma {found}, plus récent que ce serveur (schéma {expected}) : mettez le serveur à jour")]
    TooNew {
        path: PathBuf,
        found: usize,
        expected: usize,
    },
    #[error("base {path} : {source}")]
    Io { path: PathBuf, source: std::io::Error },
}

impl Db {
    pub fn open(path: &Path) -> Result<Self, DbError> {
        let sqlite = |source| DbError::Sqlite {
            path: path.to_owned(),
            source,
        };
        if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            fs::create_dir_all(dir).map_err(|source| DbError::Io {
                path: dir.to_owned(),
                source,
            })?;
        }
        let mut conn = Connection::open(path).map_err(sqlite)?;
        conn.busy_timeout(Duration::from_secs(10)).map_err(sqlite)?;
        let mode: String = conn
            .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
            .map_err(sqlite)?;
        if !mode.eq_ignore_ascii_case("wal") {
            tracing::warn!("base {} : mode WAL refusé (mode {mode})", path.display());
        }
        // FULL : aucune transaction validée perdue en cas de coupure.
        conn.execute_batch("PRAGMA synchronous = FULL; PRAGMA foreign_keys = ON;")
            .map_err(sqlite)?;
        migrate(&mut conn, path)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            path: path.to_owned(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub async fn call<F, R>(&self, f: F) -> ApiResult<R>
    where
        F: FnOnce(&mut Connection) -> ApiResult<R> + Send + 'static,
        R: Send + 'static,
    {
        let conn = Arc::clone(&self.conn);
        tokio::task::spawn_blocking(move || {
            let mut guard = conn.lock().unwrap_or_else(PoisonError::into_inner);
            f(&mut guard)
        })
        .await
        .map_err(|e| ApiError::internal("tâche de base de données", e))?
    }

    pub fn call_blocking<R>(&self, f: impl FnOnce(&mut Connection) -> R) -> R {
        let mut guard = self.conn.lock().unwrap_or_else(PoisonError::into_inner);
        f(&mut guard)
    }
}

fn migrate(conn: &mut Connection, path: &Path) -> Result<(), DbError> {
    let sqlite = |source| DbError::Sqlite {
        path: path.to_owned(),
        source,
    };
    let current: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(sqlite)?;
    let current = usize::try_from(current).unwrap_or(usize::MAX);
    if current > SCHEMA_VERSION {
        return Err(DbError::TooNew {
            path: path.to_owned(),
            found: current,
            expected: SCHEMA_VERSION,
        });
    }
    if current == SCHEMA_VERSION {
        return Ok(());
    }
    if current > 0 {
        let backup = path.with_extension(format!("avant-schema-{}", current + 1));
        if !backup.exists() {
            tracing::info!("copie de la base avant migration : {}", backup.display());
            conn.execute("VACUUM INTO ?1", params![backup.to_string_lossy()])
                .map_err(sqlite)?;
        }
    }
    for (index, sql) in MIGRATIONS.iter().enumerate().skip(current) {
        let version = index + 1;
        let tx = conn.transaction().map_err(sqlite)?;
        tx.execute_batch(sql).map_err(sqlite)?;
        tx.pragma_update(None, "user_version", version as i64).map_err(sqlite)?;
        tx.commit().map_err(sqlite)?;
        tracing::info!("base {} : schéma {version} appliqué", path.display());
    }
    Ok(())
}

pub fn get_meta(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| row.get(0))
        .optional()
}

pub fn set_meta(conn: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

pub fn delete_meta(conn: &Connection, key: &str) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM meta WHERE key = ?1", [key])?;
    Ok(())
}

pub mod meta_keys {
    pub const SERVER_ID: &str = "server_id";
    pub const DEFAULT_KEEP_LAST: &str = "default_keep_last";
    pub const ADMIN_KEY_HASH: &str = "admin_key_hash";
    /// En clair jusqu'à la première connexion, pour la réafficher au démarrage.
    pub const ADMIN_KEY_UNTIL_FIRST_LOGIN: &str = "admin_key_until_first_login";
    pub const KEEP_DAILY: &str = "keep_daily";
    pub const KEEP_WEEKLY: &str = "keep_weekly";
    pub const NOTIFICATIONS: &str = "notifications";
    pub const SILENT_NOTIFIED: &str = "silent_devices_notified";
    pub const INTEGRITY_SCHEDULE: &str = "integrity_schedule";
    pub const INTEGRITY_LAST: &str = "integrity_last";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_and_reopens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db/savesync.sqlite");
        {
            let db = Db::open(&path).unwrap();
            db.call_blocking(|conn| set_meta(conn, "x", "1")).unwrap();
        }
        let db = Db::open(&path).unwrap();
        let (value, version, fk): (Option<String>, i64, i64) = db.call_blocking(|conn| {
            (
                get_meta(conn, "x").unwrap(),
                conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap(),
                conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0)).unwrap(),
            )
        });
        assert_eq!(value.as_deref(), Some("1"));
        assert_eq!(version as usize, SCHEMA_VERSION);
        assert_eq!(fk, 1);
    }

    #[test]
    fn refuses_a_newer_schema() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("savesync.sqlite");
        drop(Db::open(&path).unwrap());
        Connection::open(&path)
            .unwrap()
            .pragma_update(None, "user_version", 999)
            .unwrap();
        assert!(matches!(Db::open(&path), Err(DbError::TooNew { found: 999, .. })));
    }
}
