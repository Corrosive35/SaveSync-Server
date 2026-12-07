use std::fmt::Write as _;
use std::sync::atomic::Ordering;

use savesync_core::time::UnixMillis;

use crate::error::{ApiError, ApiResult};
use crate::integrity;
use crate::state::AppState;

struct Gauges {
    games: i64,
    snapshots: i64,
    devices: i64,
    pending_pairings: i64,
    blobs: i64,
    content_bytes: i64,
    stored_bytes: i64,
    trash_games: i64,
    trash_snapshots: i64,
    integrity: Option<integrity::Report>,
}

/// Lecture seule : un relevé Prometheus n'écrit rien sur le disque.
pub async fn render(state: &AppState) -> ApiResult<String> {
    let gauges = state
        .db
        .call(|conn| {
            let count = |sql: &str| conn.query_row(sql, [], |row| row.get::<_, i64>(0));
            let (blobs, content_bytes, stored_bytes) = conn.query_row(
                "SELECT COUNT(*), COALESCE(SUM(size), 0), COALESCE(SUM(stored_size), 0) FROM blobs",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            Ok(Gauges {
                games: count("SELECT COUNT(*) FROM games WHERE deleted_at_ms IS NULL")?,
                snapshots: count(
                    "SELECT COUNT(*) FROM snapshots s JOIN games g ON g.id = s.game_id \
                     WHERE s.deleted_at_ms IS NULL AND g.deleted_at_ms IS NULL",
                )?,
                devices: count("SELECT COUNT(*) FROM devices WHERE revoked_at_ms IS NULL AND token_hash IS NOT NULL")?,
                pending_pairings: conn.query_row(
                    "SELECT COUNT(*) FROM pairing_requests WHERE status = 'pending' AND expires_at_ms > ?1",
                    [UnixMillis::now().0],
                    |row| row.get(0),
                )?,
                blobs,
                content_bytes,
                stored_bytes,
                trash_games: count("SELECT COUNT(*) FROM games WHERE deleted_at_ms IS NOT NULL")?,
                trash_snapshots: count("SELECT COUNT(*) FROM snapshots WHERE deleted_at_ms IS NOT NULL")?,
                integrity: integrity::last_report(conn)?,
            })
        })
        .await?;
    let data_dir = state.config.data_dir.clone();
    let (free, total) =
        tokio::task::spawn_blocking(move || (fs4::available_space(&data_dir).ok(), fs4::total_space(&data_dir).ok()))
            .await
            .map_err(|e| ApiError::internal("métriques", e))?;
    let counters = &state.counters;
    let mut out = format!(
        "# HELP savesync_info Version du serveur.\n# TYPE savesync_info gauge\nsavesync_info{{version=\"{}\"}} 1\n",
        env!("CARGO_PKG_VERSION")
    );
    let mut metric = |name: &str, kind: &str, help: &str, value: String| {
        let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} {kind}\n{name} {value}");
    };
    metric("savesync_games", "gauge", "Jeux sauvegardés.", gauges.games.to_string());
    metric(
        "savesync_snapshots",
        "gauge",
        "Versions gardées.",
        gauges.snapshots.to_string(),
    );
    metric(
        "savesync_devices",
        "gauge",
        "Appareils reliés.",
        gauges.devices.to_string(),
    );
    metric(
        "savesync_pairing_requests_pending",
        "gauge",
        "Demandes d'appairage en attente.",
        gauges.pending_pairings.to_string(),
    );
    metric(
        "savesync_blobs",
        "gauge",
        "Fichiers distincts stockés.",
        gauges.blobs.to_string(),
    );
    metric(
        "savesync_content_bytes",
        "gauge",
        "Taille des fichiers avant compression.",
        gauges.content_bytes.to_string(),
    );
    metric(
        "savesync_stored_bytes",
        "gauge",
        "Taille sur le disque.",
        gauges.stored_bytes.to_string(),
    );
    metric(
        "savesync_trash_games",
        "gauge",
        "Jeux dans la corbeille.",
        gauges.trash_games.to_string(),
    );
    metric(
        "savesync_trash_snapshots",
        "gauge",
        "Versions dans la corbeille.",
        gauges.trash_snapshots.to_string(),
    );
    if let Some(free) = free {
        metric(
            "savesync_disk_free_bytes",
            "gauge",
            "Espace libre du disque des données.",
            free.to_string(),
        );
    }
    if let Some(total) = total {
        metric(
            "savesync_disk_total_bytes",
            "gauge",
            "Taille du disque des données.",
            total.to_string(),
        );
    }
    if let Some(report) = &gauges.integrity {
        metric(
            "savesync_integrity_last_run_timestamp_seconds",
            "gauge",
            "Début du dernier contrôle d'intégrité.",
            (report.started_at_ms / 1000).to_string(),
        );
        metric(
            "savesync_integrity_problems",
            "gauge",
            "Fichiers absents ou abîmés au dernier contrôle.",
            report.problem_count.to_string(),
        );
    }
    let load = |c: &std::sync::atomic::AtomicU64| c.load(Ordering::Relaxed).to_string();
    metric(
        "savesync_blobs_received_total",
        "counter",
        "Fichiers reçus depuis le démarrage.",
        load(&counters.blobs_received),
    );
    metric(
        "savesync_bytes_received_total",
        "counter",
        "Octets reçus depuis le démarrage.",
        load(&counters.bytes_received),
    );
    metric(
        "savesync_snapshots_created_total",
        "counter",
        "Versions enregistrées depuis le démarrage.",
        load(&counters.snapshots_created),
    );
    metric(
        "savesync_conflicts_total",
        "counter",
        "Parties différentes reçues depuis le démarrage.",
        load(&counters.conflicts),
    );
    metric(
        "savesync_uploads_opened_total",
        "counter",
        "Envois par morceaux commencés depuis le démarrage.",
        load(&counters.uploads_opened),
    );
    metric(
        "savesync_uploads_open",
        "gauge",
        "Envois par morceaux en cours.",
        state.uploads.len().to_string(),
    );
    metric(
        "savesync_event_clients",
        "gauge",
        "Clients connectés au flux d'événements.",
        state.events.clients().to_string(),
    );
    metric(
        "savesync_start_time_seconds",
        "gauge",
        "Démarrage du serveur.",
        (state.started_at_ms / 1000).to_string(),
    );
    Ok(out)
}
