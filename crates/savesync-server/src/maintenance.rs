use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use rusqlite::params;
use savesync_core::Sha256;
use savesync_core::time::UnixMillis;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::time::{Instant, interval_at};

use crate::api::{invitations, pairing};
use crate::audit::{self, Actor};
use crate::blobs::sync_dir;
use crate::db::{self, Db, meta_keys};
use crate::error::{ApiError, ApiResult};
use crate::repo::immediate;
use crate::state::AppState;
use crate::{integrity, notify, retention, trash};

const FIRST_RUN_DELAY: Duration = Duration::from_secs(10 * 60);
const CLEANUP_INTERVAL: Duration = Duration::from_secs(3600);

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GcReport {
    pub deleted_blobs: usize,
    pub freed_bytes: u64,
    pub orphan_files: usize,
}

pub async fn collect_garbage(state: &AppState) -> ApiResult<GcReport> {
    let _gate = state.blob_gate.write().await;
    let grace = state.config.gc_grace;
    let cutoff = UnixMillis::now().0 - i64::try_from(grace.as_millis()).unwrap_or(i64::MAX);
    let (victims, known) = state
        .db
        .call(move |conn| {
            let candidates: Vec<(String, i64)> = {
                let mut statement = conn.prepare(
                    "SELECT sha256, stored_size FROM blobs b WHERE touched_at_ms <= ?1 \
                     AND NOT EXISTS (SELECT 1 FROM snapshot_blobs s WHERE s.sha256 = b.sha256)",
                )?;
                statement
                    .query_map([cutoff], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?
            };
            if !candidates.is_empty() {
                let tx = immediate(conn)?;
                for (hash, _) in &candidates {
                    tx.execute("DELETE FROM blobs WHERE sha256 = ?1", params![hash])?;
                }
                tx.commit()?;
            }
            let known: HashSet<String> = {
                let mut statement = conn.prepare("SELECT sha256 FROM blobs")?;
                statement
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?
            };
            Ok((candidates, known))
        })
        .await?;
    let store = state.blobs.clone();
    let report = tokio::task::spawn_blocking(move || -> io::Result<GcReport> {
        let mut report = GcReport::default();
        for (hash, stored) in &victims {
            if let Ok(hash) = hash.parse::<Sha256>() {
                store.remove(&hash)?;
                report.deleted_blobs += 1;
                report.freed_bytes += u64::try_from(*stored).unwrap_or(0);
            }
        }
        let limit = SystemTime::now().checked_sub(grace).unwrap_or(SystemTime::UNIX_EPOCH);
        for (hash, modified) in store.list()? {
            if !known.contains(&hash.to_hex()) && modified <= limit {
                store.remove(&hash)?;
                report.orphan_files += 1;
            }
        }
        Ok(report)
    })
    .await
    .map_err(|e| ApiError::internal("ménage", e))?
    .map_err(|e| ApiError::internal("ménage", e))?;
    if report != GcReport::default() {
        tracing::info!(
            "ménage : {} blob(s) supprimé(s), {} octets libérés, {} fichier(s) orphelin(s)",
            report.deleted_blobs,
            report.freed_bytes,
            report.orphan_files
        );
    }
    Ok(report)
}

/// Ne copie que si la base a changé : les disques d'Unraid peuvent dormir.
pub fn backup_database(db: &Db, dir: &Path, keep: usize, last_changes: Option<u64>) -> io::Result<Option<u64>> {
    let changes = db.call_blocking(|conn| conn.total_changes());
    if last_changes == Some(changes) {
        return Ok(last_changes);
    }
    fs::create_dir_all(dir)?;
    let name = format!("savesync-{}.sqlite", file_stamp(UnixMillis::now()));
    let target = dir.join(&name);
    let tmp = dir.join(format!(".{name}.tmp"));
    let _ = fs::remove_file(&tmp);
    db.call_blocking(|conn| conn.execute("VACUUM INTO ?1", [tmp.to_string_lossy()]))
        .map_err(io::Error::other)?;
    fs::OpenOptions::new().write(true).open(&tmp)?.sync_all()?;
    fs::rename(&tmp, &target)?;
    sync_dir(dir)?;
    let mut copies: Vec<PathBuf> = fs::read_dir(dir)?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("savesync-") && n.ends_with(".sqlite"))
        })
        .collect();
    copies.sort();
    let excess = copies.len().saturating_sub(keep.max(1));
    for old in &copies[..excess] {
        fs::remove_file(old)?;
    }
    tracing::info!("copie de la base : {}", target.display());
    Ok(Some(changes))
}

/// UTC et triable : la rotation des copies trie les noms.
fn file_stamp(time: UnixMillis) -> String {
    let seconds = time.0.div_euclid(1000);
    let (year, month, day) = crate::api::snapshots::civil_from_days(seconds.div_euclid(86_400));
    let in_day = seconds.rem_euclid(86_400);
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}-{:03}",
        in_day / 3600,
        (in_day % 3600) / 60,
        in_day % 60,
        time.0.rem_euclid(1000)
    )
}

pub async fn expire_trash(state: &AppState, now: UnixMillis) -> ApiResult<trash::PurgeReport> {
    state
        .db
        .call(move |conn| {
            let report = trash::purge_expired(conn, now)?;
            if report != trash::PurgeReport::default() {
                let detail = format!(
                    "{} jeu(x) et {} version(s) restés {} jours dans la corbeille",
                    report.games,
                    report.snapshots,
                    trash::TRASH_DAYS
                );
                audit::record(conn, Actor::System, "trash_expired", None, Some(&detail))?;
                tracing::info!("corbeille : {detail}");
            }
            audit::rotate(conn)?;
            Ok(report)
        })
        .await
}

const DAY_MS: i64 = 86_400_000;

/// Lecture seule tant qu'aucun nouvel appareil muet n'est trouvé : les disques peuvent dormir.
pub async fn check_silent_devices(state: &AppState, now: UnixMillis) -> ApiResult<usize> {
    let silent = state
        .db
        .call(move |conn| {
            let settings = notify::load(conn)?;
            let any_enabled = notify::Service::ALL
                .iter()
                .any(|s| settings.target(*s).is_some_and(|t| t.enabled));
            if !any_enabled || !settings.wants(notify::Event::DeviceSilent) {
                return Ok(Vec::new());
            }
            let cutoff = now.0 - i64::from(settings.device_silent_days) * DAY_MS;
            let devices: Vec<(String, String, i64)> = {
                let mut statement = conn.prepare(
                    "SELECT id, name, COALESCE(last_seen_at_ms, paired_at_ms) FROM devices \
                     WHERE revoked_at_ms IS NULL AND token_hash IS NOT NULL \
                     AND COALESCE(last_seen_at_ms, paired_at_ms) < ?1",
                )?;
                statement
                    .query_map([cutoff], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                    .collect::<rusqlite::Result<_>>()?
            };
            let notified: std::collections::BTreeMap<String, i64> = db::get_meta(conn, meta_keys::SILENT_NOTIFIED)?
                .and_then(|text| serde_json::from_str(&text).ok())
                .unwrap_or_default();
            let fresh: Vec<(String, String, i64)> = devices
                .iter()
                .filter(|(id, _, seen)| notified.get(id) != Some(seen))
                .cloned()
                .collect();
            if !fresh.is_empty() {
                let current: std::collections::BTreeMap<&String, i64> =
                    devices.iter().map(|(id, _, seen)| (id, *seen)).collect();
                let text = serde_json::to_string(&current).map_err(|e| ApiError::internal("appareils muets", e))?;
                db::set_meta(conn, meta_keys::SILENT_NOTIFIED, &text)?;
            }
            Ok(fresh)
        })
        .await?;
    for (id, name, seen) in &silent {
        let days = (now.0 - seen) / DAY_MS;
        notify::send(
            state,
            notify::Event::DeviceSilent,
            id,
            notify::Message {
                title: format!("SaveSync : « {name} » ne donne plus de nouvelles"),
                body: format!(
                    "L'appareil « {name} » n'a pas contacté le serveur depuis {days} jours. Si vous jouez encore \
                     dessus, ouvrez SaveSync pour vérifier qu'il est toujours relié."
                ),
                urgent: false,
            },
        );
    }
    Ok(silent.len())
}

fn check_disk(state: &AppState) {
    let dir = &state.config.data_dir;
    let (Ok(free), Ok(total)) = (fs4::available_space(dir), fs4::total_space(dir)) else {
        return;
    };
    let threshold = state.config.min_free_bytes.saturating_mul(2).max(total / 20);
    if free < threshold {
        state.warn_disk_low(free);
    }
}

/// Seulement en mémoire et dans `tmp/` : rien n'est écrit quand aucune session n'a expiré.
pub async fn expire_uploads(state: &AppState, now: UnixMillis) -> usize {
    let expired = state.uploads.expire(now);
    let count = expired.len();
    if count > 0 {
        let _ = tokio::task::spawn_blocking(move || drop(expired)).await;
        tracing::info!("{count} envoi(s) abandonné(s) depuis plus de 24 h : fichiers partiels supprimés");
    }
    count
}

async fn cleanup(state: &AppState) -> ApiResult<()> {
    state
        .db
        .call(|conn| {
            let removed = pairing::cleanup(conn)? + invitations::cleanup(conn)?;
            let now = UnixMillis::now().0;
            let expired: i64 = conn.query_row(
                "SELECT COUNT(*) FROM admin_sessions WHERE expires_at_ms <= ?1",
                [now],
                |row| row.get(0),
            )?;
            if expired > 0 {
                conn.execute("DELETE FROM admin_sessions WHERE expires_at_ms <= ?1", [now])?;
            }
            if removed > 0 {
                tracing::debug!("nettoyage : {removed} demande(s) d'appairage ou appareil(s) jamais relié(s)");
            }
            Ok(())
        })
        .await
}

pub async fn run(state: AppState, mut shutdown: watch::Receiver<bool>) {
    let start = Instant::now() + FIRST_RUN_DELAY;
    let mut cleanup_tick = interval_at(start, CLEANUP_INTERVAL);
    let mut gc_tick = interval_at(start, state.config.gc_interval);
    let mut last_backup = None;
    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = cleanup_tick.tick() => {
                if let Err(e) = cleanup(&state).await {
                    tracing::warn!("nettoyage : {e:?}");
                }
                expire_uploads(&state, UnixMillis::now()).await;
                check_disk(&state);
                if let Err(e) = check_silent_devices(&state, UnixMillis::now()).await {
                    tracing::warn!("appareils muets : {e:?}");
                }
            }
            _ = gc_tick.tick() => {
                // La rétention suit le réglage même sans nouvel envoi depuis son changement.
                if let Err(e) = state.db.call(|conn| Ok(retention::apply_all(conn, UnixMillis::now())?)).await {
                    tracing::warn!("rétention : {e:?}");
                }
                if let Err(e) = expire_trash(&state, UnixMillis::now()).await {
                    tracing::warn!("corbeille : {e:?}");
                }
                if let Err(e) = collect_garbage(&state).await {
                    tracing::warn!("ménage : {e:?}");
                }
                let db = state.db.clone();
                let dir = state.config.backups_dir();
                let keep = state.config.db_backups_kept;
                let previous = last_backup;
                match tokio::task::spawn_blocking(move || backup_database(&db, &dir, keep, previous)).await {
                    Ok(Ok(changes)) => last_backup = changes,
                    Ok(Err(e)) => tracing::warn!("copie de la base impossible : {e}"),
                    Err(e) => tracing::warn!("copie de la base impossible : {e}"),
                }
                // Juste après le ménage, qui a déjà réveillé les disques.
                match state.db.call(|conn| Ok(integrity::is_due(conn, UnixMillis::now())?)).await {
                    Ok(true) => {
                        if let Err(e) = integrity::run(&state, Actor::System).await {
                            tracing::warn!("contrôle d'intégrité : {e:?}");
                        }
                    }
                    Ok(false) => {}
                    Err(e) => tracing::warn!("contrôle d'intégrité : {e:?}"),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps() {
        assert_eq!(file_stamp(UnixMillis(1_764_424_800_042)), "20251129-140000-042");
    }

    #[test]
    fn backups_rotate_and_skip_when_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("savesync.sqlite")).unwrap();
        let backups = dir.path().join("backups");
        let first = backup_database(&db, &backups, 2, None).unwrap();
        assert_eq!(fs::read_dir(&backups).unwrap().count(), 1);
        assert_eq!(backup_database(&db, &backups, 2, first).unwrap(), first);
        assert_eq!(fs::read_dir(&backups).unwrap().count(), 1);
        for i in 0..3 {
            db.call_blocking(|conn| crate::db::set_meta(conn, "x", &i.to_string()))
                .unwrap();
            backup_database(&db, &backups, 2, None).unwrap();
            std::thread::sleep(Duration::from_millis(5)); // noms à la milliseconde
        }
        assert_eq!(fs::read_dir(&backups).unwrap().count(), 2);
    }
}
