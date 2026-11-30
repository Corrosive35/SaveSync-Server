use std::io;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};
use savesync_core::Sha256;
use savesync_core::time::UnixMillis;
use serde::{Deserialize, Serialize};

use crate::audit::{self, Actor};
use crate::blobs::BlobStore;
use crate::db::{self, meta_keys};
use crate::error::{ApiError, ApiResult};
use crate::notify;
use crate::state::AppState;

const BATCH: usize = 64;
const PAUSE: Duration = Duration::from_millis(20);
const MAX_PROBLEMS: usize = 100;
const DAY_MS: i64 = 86_400_000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Schedule {
    Off,
    #[default]
    Weekly,
    Monthly,
}

impl Schedule {
    const fn period_ms(self) -> Option<i64> {
        match self {
            Self::Off => None,
            Self::Weekly => Some(7 * DAY_MS),
            Self::Monthly => Some(30 * DAY_MS),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProblemKind {
    /// Fichier absent : retiré de l'index, le prochain envoi d'un appareil qui l'a encore le remettra.
    Missing,
    /// Contenu faux : mis de côté dans `quarantine/`, même réparation.
    Damaged,
    /// Erreur du système (disque) : rien n'est touché.
    Unreadable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    pub sha256: Sha256,
    pub kind: ProblemKind,
    pub affected: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub started_at_ms: i64,
    pub finished_at_ms: Option<i64>,
    pub total_blobs: u64,
    pub checked_blobs: u64,
    pub checked_bytes: u64,
    pub problem_count: u64,
    pub problems: Vec<Problem>,
    pub interrupted: bool,
}

#[derive(Debug, Default)]
pub struct Integrity {
    running: Mutex<Option<Report>>,
}

impl Integrity {
    pub fn progress(&self) -> Option<Report> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Marqué en cours avant de rendre la main : un relevé lu juste après le lancement n'est jamais l'ancien.
    pub fn try_start(&self, started: UnixMillis) -> bool {
        let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        if running.is_some() {
            return false;
        }
        *running = Some(Report {
            started_at_ms: started.0,
            ..Report::default()
        });
        true
    }

    fn update(&self, f: impl FnOnce(&mut Report)) {
        if let Some(report) = self.running.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
            f(report);
        }
    }
}

pub fn schedule(conn: &Connection) -> rusqlite::Result<Schedule> {
    Ok(db::get_meta(conn, meta_keys::INTEGRITY_SCHEDULE)?
        .and_then(|text| serde_json::from_value(serde_json::Value::String(text)).ok())
        .unwrap_or_default())
}

pub fn set_schedule(conn: &Connection, schedule: Schedule) -> rusqlite::Result<()> {
    db::set_meta(
        conn,
        meta_keys::INTEGRITY_SCHEDULE,
        &crate::repo::enum_to_text(&schedule),
    )
}

pub fn last_report(conn: &Connection) -> rusqlite::Result<Option<Report>> {
    Ok(db::get_meta(conn, meta_keys::INTEGRITY_LAST)?.and_then(|text| serde_json::from_str(&text).ok()))
}

pub fn is_due(conn: &Connection, now: UnixMillis) -> rusqlite::Result<bool> {
    let Some(period) = schedule(conn)?.period_ms() else {
        return Ok(false);
    };
    Ok(match last_report(conn)? {
        Some(report) => now.0 - report.started_at_ms >= period,
        None => true,
    })
}

fn is_os_error(error: &io::Error) -> bool {
    error.raw_os_error().is_some() && error.kind() != io::ErrorKind::NotFound
}

pub fn verify(store: &BlobStore, hash: &Sha256, size: u64) -> Result<(), ProblemKind> {
    let reader = match store.open_reader(hash) {
        Ok(reader) => reader,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(ProblemKind::Missing),
        Err(e) if is_os_error(&e) => return Err(ProblemKind::Unreadable),
        Err(_) => return Err(ProblemKind::Damaged),
    };
    match Sha256::digest_reader(reader) {
        Ok((actual, read)) if actual == *hash && read == size => Ok(()),
        Ok(_) => Err(ProblemKind::Damaged),
        Err(e) if is_os_error(&e) => Err(ProblemKind::Unreadable),
        Err(_) => Err(ProblemKind::Damaged),
    }
}

fn affected(conn: &Connection, hash: &Sha256) -> rusqlite::Result<Vec<String>> {
    let mut statement = conn.prepare_cached(
        "SELECT g.name, s.seq FROM snapshot_blobs sb \
         JOIN snapshots s ON s.id = sb.snapshot_id JOIN games g ON g.id = s.game_id \
         WHERE sb.sha256 = ?1 ORDER BY g.name, s.seq LIMIT 5",
    )?;
    statement
        .query_map([hash.to_hex()], |row| {
            Ok(format!("{} n° {}", row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?
        .collect()
}

pub async fn run(state: &AppState, actor: Actor) -> ApiResult<Report> {
    let started = UnixMillis::now();
    if !state.integrity.try_start(started) {
        return Err(ApiError::bad_request("un contrôle d'intégrité est déjà en cours"));
    }
    run_started(state, actor, started).await
}

/// Après [`Integrity::try_start`].
pub async fn run_started(state: &AppState, actor: Actor, started: UnixMillis) -> ApiResult<Report> {
    let result = check_and_save(state, actor, started).await;
    // Après l'enregistrement : « fini » ne doit jamais s'afficher avec le relevé précédent.
    *state.integrity.running.lock().unwrap_or_else(PoisonError::into_inner) = None;
    let report = result?;
    if report.problem_count > 0 {
        tracing::error!("contrôle d'intégrité : {} fichier(s) en défaut", report.problem_count);
        let mut body = format!(
            "{} fichier(s) sur {} sont absents ou abîmés sur le serveur.",
            report.problem_count, report.total_blobs
        );
        let versions: Vec<&str> = report
            .problems
            .iter()
            .flat_map(|p| p.affected.iter().map(String::as_str))
            .take(5)
            .collect();
        if !versions.is_empty() {
            body.push_str(&format!(" Versions touchées : {}.", versions.join(", ")));
        }
        body.push_str(" Le détail est dans l'interface web du serveur.");
        notify::send(
            state,
            notify::Event::IntegrityError,
            "integrity",
            notify::Message {
                title: "SaveSync : fichiers abîmés sur le serveur".into(),
                body,
                urgent: true,
            },
        );
    } else {
        tracing::info!(
            "contrôle d'intégrité : {} fichier(s), aucun problème",
            report.checked_blobs
        );
    }
    Ok(report)
}

async fn check_and_save(state: &AppState, actor: Actor, started: UnixMillis) -> ApiResult<Report> {
    let report = check_all(state, started).await?;
    let summary = if report.interrupted {
        "contrôle interrompu par l'arrêt du serveur".to_owned()
    } else {
        format!(
            "{} fichier(s) vérifié(s), {} problème(s)",
            report.checked_blobs, report.problem_count
        )
    };
    let saved = report.clone();
    state
        .db
        .call(move |conn| {
            let text = serde_json::to_string(&saved).map_err(|e| ApiError::internal("intégrité", e))?;
            db::set_meta(conn, meta_keys::INTEGRITY_LAST, &text)?;
            audit::record(conn, actor, "integrity_check", None, Some(&summary))?;
            Ok(())
        })
        .await?;
    Ok(report)
}

async fn check_all(state: &AppState, started: UnixMillis) -> ApiResult<Report> {
    let blobs: Vec<(Sha256, u64)> = state
        .db
        .call(|conn| {
            let mut statement = conn.prepare("SELECT sha256, size FROM blobs ORDER BY sha256")?;
            let rows = statement
                .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows
                .into_iter()
                .filter_map(|(hash, size)| Some((hash.parse().ok()?, u64::try_from(size).unwrap_or(0))))
                .collect())
        })
        .await?;
    let total = blobs.len() as u64;
    state.integrity.update(|report| report.total_blobs = total);
    let (_, closed) = state.events.subscribe();
    let mut found: Vec<(Sha256, u64)> = Vec::new();
    let mut interrupted = false;
    for batch in blobs.chunks(BATCH) {
        if *closed.borrow() {
            interrupted = true;
            break;
        }
        let store = state.blobs.clone();
        let batch = batch.to_vec();
        let count = batch.len() as u64;
        let (bytes, problems) = tokio::task::spawn_blocking(move || {
            let mut bytes = 0u64;
            let mut problems = Vec::new();
            for (hash, size) in batch {
                match verify(&store, &hash, size) {
                    Ok(()) => bytes += size,
                    Err(_) => problems.push((hash, size)),
                }
            }
            (bytes, problems)
        })
        .await
        .map_err(|e| ApiError::internal("intégrité", e))?;
        state.integrity.update(|report| {
            report.checked_blobs += count;
            report.checked_bytes += bytes;
            report.problem_count += problems.len() as u64;
        });
        found.extend(problems);
        tokio::time::sleep(PAUSE).await;
    }
    let mut report = state.integrity.progress().unwrap_or_default();
    report.started_at_ms = started.0;
    report.interrupted = interrupted;
    report.problems = repair(state, found).await?;
    report.problem_count = report.problems.len() as u64;
    report.finished_at_ms = Some(UnixMillis::now().0);
    Ok(report)
}

/// Revérifié sous le verrou du ménage : un blob supprimé entre-temps par le ménage n'est pas un problème.
async fn repair(state: &AppState, found: Vec<(Sha256, u64)>) -> ApiResult<Vec<Problem>> {
    if found.is_empty() {
        return Ok(Vec::new());
    }
    let _gate = state.blob_gate.write().await;
    let still_indexed = state
        .db
        .call(move |conn| {
            let mut kept = Vec::new();
            for (hash, size) in found {
                if record_size(conn, &hash)? == Some(size) {
                    kept.push((hash, size));
                }
            }
            Ok(kept)
        })
        .await?;
    let store = state.blobs.clone();
    let quarantine = state.config.quarantine_dir();
    let confirmed = tokio::task::spawn_blocking(move || {
        let mut confirmed = Vec::new();
        for (hash, size) in still_indexed {
            match verify(&store, &hash, size) {
                Ok(()) => {}
                Err(ProblemKind::Damaged) => {
                    if let Err(e) = store.quarantine(&hash, &quarantine) {
                        tracing::warn!("blob {hash} : mise de côté impossible ({e})");
                        confirmed.push((hash, ProblemKind::Unreadable));
                    } else {
                        confirmed.push((hash, ProblemKind::Damaged));
                    }
                }
                Err(kind) => confirmed.push((hash, kind)),
            }
        }
        confirmed
    })
    .await
    .map_err(|e| ApiError::internal("intégrité", e))?;
    state
        .db
        .call(move |conn| {
            let mut problems = Vec::new();
            for (hash, kind) in confirmed {
                let affected = affected(conn, &hash)?;
                if kind != ProblemKind::Unreadable {
                    conn.execute("DELETE FROM blobs WHERE sha256 = ?1", [hash.to_hex()])?;
                }
                if problems.len() < MAX_PROBLEMS {
                    problems.push(Problem {
                        sha256: hash,
                        kind,
                        affected,
                    });
                }
            }
            Ok(problems)
        })
        .await
}

fn record_size(conn: &Connection, hash: &Sha256) -> rusqlite::Result<Option<u64>> {
    Ok(conn
        .query_row(
            "SELECT size FROM blobs WHERE sha256 = ?1",
            params![hash.to_hex()],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
        .map(|n| u64::try_from(n).unwrap_or(0)))
}
