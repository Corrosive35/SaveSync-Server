use std::io;

use axum::Json;
use axum::body::Body;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use bytes::Bytes;
use savesync_core::api::ServerEvent;
use savesync_core::ids::SnapshotId;
use savesync_core::time::UnixMillis;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use super::snapshots::ChannelWriter;
use super::{ApiJson, parse_game_key, parse_id};
use crate::archive;
use crate::audit::{self, Actor, AuditEntry};
use crate::auth::AdminOnly;
use crate::db::DEFAULT_USER_ID;
use crate::error::{ApiError, ApiResult};
use crate::integrity;
use crate::locations;
use crate::notify::{self, Delivery, SettingsUpdate, SettingsView};
use crate::repo::{self, immediate};
use crate::state::AppState;
use crate::trash::{self, RestoredGame, Trash};

pub const TRASH: &str = "/admin/api/trash";
pub const TRASH_GAME: &str = "/admin/api/trash/games/{id}";
pub const TRASH_GAME_RESTORE: &str = "/admin/api/trash/games/{id}/restore";
pub const TRASH_SNAPSHOT: &str = "/admin/api/trash/snapshots/{snapshot_id}";
pub const TRASH_SNAPSHOT_RESTORE: &str = "/admin/api/trash/snapshots/{snapshot_id}/restore";
pub const GAME: &str = "/admin/api/games/{key}";
pub const GAME_SNAPSHOT: &str = "/admin/api/games/{key}/snapshots/{snapshot_id}";
pub const GAME_MERGE: &str = "/admin/api/games/{key}/merge";
pub const GAME_LOCATIONS: &str = "/admin/api/games/{key}/locations";
pub const AUDIT: &str = "/admin/api/audit";
pub const NOTIFICATIONS: &str = "/admin/api/notifications";
pub const NOTIFICATIONS_TEST: &str = "/admin/api/notifications/test";
pub const INTEGRITY: &str = "/admin/api/integrity";
pub const EXPORT_READABLE: &str = "/admin/api/export/sauvegardes.zip";
pub const EXPORT_ARCHIVE: &str = "/admin/api/export/archive.zip";

pub async fn trash_list(State(state): State<AppState>, _admin: AdminOnly) -> ApiResult<Json<Trash>> {
    Ok(Json(state.db.call(|conn| Ok(trash::list(conn)?)).await?))
}

pub async fn delete_game(
    State(state): State<AppState>,
    _admin: AdminOnly,
    Path(key): Path<String>,
) -> ApiResult<StatusCode> {
    let key = parse_game_key(&key)?;
    state
        .db
        .call(move |conn| {
            let tx = immediate(conn)?;
            let game = repo::require_game(&tx, DEFAULT_USER_ID, &key)?;
            trash::trash_game(&tx, &game, UnixMillis::now())?;
            audit::record(
                &tx,
                Actor::Admin,
                "game_trashed",
                Some(&game.name),
                Some(&game.key.to_string()),
            )?;
            tx.commit()?;
            Ok(())
        })
        .await?;
    state.events.publish(ServerEvent::GamesChanged);
    Ok(StatusCode::NO_CONTENT)
}

pub async fn delete_snapshot(
    State(state): State<AppState>,
    _admin: AdminOnly,
    Path((key, snapshot_id)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    let key = parse_game_key(&key)?;
    let id: SnapshotId = parse_id(&snapshot_id, "identifiant de version")?;
    state
        .db
        .call(move |conn| {
            let tx = immediate(conn)?;
            let game = repo::require_game(&tx, DEFAULT_USER_ID, &key)?;
            let summary = trash::trash_snapshot(&tx, &game, &id, UnixMillis::now())?;
            let target = format!("{} n° {}", game.name, summary.seq);
            audit::record(&tx, Actor::Admin, "snapshot_trashed", Some(&target), None)?;
            tx.commit()?;
            Ok(())
        })
        .await?;
    state.events.publish(ServerEvent::GamesChanged);
    Ok(StatusCode::NO_CONTENT)
}

pub async fn restore_game(
    State(state): State<AppState>,
    _admin: AdminOnly,
    Path(id): Path<i64>,
) -> ApiResult<Json<RestoredGame>> {
    let restored = state
        .db
        .call(move |conn| {
            let tx = immediate(conn)?;
            let restored = trash::restore_game(&tx, DEFAULT_USER_ID, id)?;
            let detail = restored
                .merged
                .then_some("clé reprise entre-temps : versions rattachées au jeu actuel");
            audit::record(
                &tx,
                Actor::Admin,
                "game_restored",
                Some(&restored.key.to_string()),
                detail,
            )?;
            tx.commit()?;
            Ok(restored)
        })
        .await?;
    state.events.publish(ServerEvent::GamesChanged);
    Ok(Json(restored))
}

pub async fn restore_snapshot(
    State(state): State<AppState>,
    _admin: AdminOnly,
    Path(snapshot_id): Path<String>,
) -> ApiResult<StatusCode> {
    let id: SnapshotId = parse_id(&snapshot_id, "identifiant de version")?;
    state
        .db
        .call(move |conn| {
            let tx = immediate(conn)?;
            let (key, seq) = trash::restore_snapshot(&tx, DEFAULT_USER_ID, &id)?;
            let target = format!("{key} n° {seq}");
            audit::record(&tx, Actor::Admin, "snapshot_restored", Some(&target), Some("épinglée"))?;
            tx.commit()?;
            Ok(())
        })
        .await?;
    state.events.publish(ServerEvent::GamesChanged);
    Ok(StatusCode::NO_CONTENT)
}

pub async fn purge_game(
    State(state): State<AppState>,
    _admin: AdminOnly,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    state
        .db
        .call(move |conn| {
            let tx = immediate(conn)?;
            let name = trash::purge_game(&tx, DEFAULT_USER_ID, id)?;
            audit::record(
                &tx,
                Actor::Admin,
                "trash_purged",
                Some(&name),
                Some("jeu supprimé définitivement"),
            )?;
            tx.commit()?;
            Ok(())
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn purge_snapshot(
    State(state): State<AppState>,
    _admin: AdminOnly,
    Path(snapshot_id): Path<String>,
) -> ApiResult<StatusCode> {
    let id: SnapshotId = parse_id(&snapshot_id, "identifiant de version")?;
    state
        .db
        .call(move |conn| {
            let tx = immediate(conn)?;
            let (key, seq) = trash::purge_snapshot(&tx, DEFAULT_USER_ID, &id)?;
            let target = format!("{key} n° {seq}");
            audit::record(
                &tx,
                Actor::Admin,
                "trash_purged",
                Some(&target),
                Some("version supprimée définitivement"),
            )?;
            tx.commit()?;
            Ok(())
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
pub struct MergeRequest {
    pub into: String,
}

pub async fn merge_game(
    State(state): State<AppState>,
    _admin: AdminOnly,
    Path(key): Path<String>,
    ApiJson(request): ApiJson<MergeRequest>,
) -> ApiResult<Json<savesync_core::api::GameSummary>> {
    let source_key = parse_game_key(&key)?;
    let target_key = parse_game_key(&request.into)?;
    let summary = state
        .db
        .call(move |conn| {
            let tx = immediate(conn)?;
            let source = repo::require_game(&tx, DEFAULT_USER_ID, &source_key)?;
            let target = repo::require_game(&tx, DEFAULT_USER_ID, &target_key)?;
            trash::merge_games(&tx, DEFAULT_USER_ID, &source, &target, true)?;
            let detail = format!("« {} » ({}) rattaché à « {} »", source.name, source.key, target.name);
            audit::record(
                &tx,
                Actor::Admin,
                "games_merged",
                Some(&target.key.to_string()),
                Some(&detail),
            )?;
            let merged = repo::require_game(&tx, DEFAULT_USER_ID, &target.key)?;
            let summary = repo::game_summary(&tx, &merged)?;
            tx.commit()?;
            Ok(summary)
        })
        .await?;
    state.events.publish(ServerEvent::GamesChanged);
    Ok(Json(summary))
}

#[derive(Debug, Serialize)]
pub struct StoredLocations {
    pub locations: Vec<locations::StoredLocation>,
}

/// Toutes les lignes, y compris celles jamais servies aux appareils (motif refusé, type inconnu), pour les retirer.
pub async fn game_locations(
    State(state): State<AppState>,
    _admin: AdminOnly,
    Path(key): Path<String>,
) -> ApiResult<Json<StoredLocations>> {
    let key = parse_game_key(&key)?;
    let locations = state
        .db
        .call(move |conn| {
            let game = repo::require_game(conn, DEFAULT_USER_ID, &key)?;
            Ok(locations::list_stored(conn, game.id)?)
        })
        .await?;
    Ok(Json(StoredLocations { locations }))
}

#[derive(Debug, Default, Deserialize)]
pub struct AuditQuery {
    pub before: Option<i64>,
    pub limit: Option<u32>,
}

#[derive(Debug, Serialize)]
pub struct AuditList {
    pub entries: Vec<AuditEntry>,
}

pub async fn audit_list(
    State(state): State<AppState>,
    _admin: AdminOnly,
    query: Result<Query<AuditQuery>, QueryRejection>,
) -> ApiResult<Json<AuditList>> {
    let Query(query) = query.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let limit = query.limit.unwrap_or(100).clamp(1, 500);
    let entries = state
        .db
        .call(move |conn| Ok(audit::list(conn, query.before, limit)?))
        .await?;
    Ok(Json(AuditList { entries }))
}

pub async fn notifications(State(state): State<AppState>, _admin: AdminOnly) -> ApiResult<Json<SettingsView>> {
    let settings = state.db.call(|conn| Ok(notify::load(conn)?)).await?;
    Ok(Json(SettingsView::from(&settings)))
}

pub async fn update_notifications(
    State(state): State<AppState>,
    _admin: AdminOnly,
    ApiJson(update): ApiJson<SettingsUpdate>,
) -> ApiResult<Json<SettingsView>> {
    let settings = state
        .db
        .call(move |conn| {
            let tx = immediate(conn)?;
            let (settings, changes) =
                notify::apply_update(notify::load(&tx)?, &update).map_err(ApiError::bad_request)?;
            notify::save(&tx, &settings)?;
            if !changes.is_empty() {
                audit::record(
                    &tx,
                    Actor::Admin,
                    "notifications_changed",
                    None,
                    Some(&changes.join(" ; ")),
                )?;
            }
            tx.commit()?;
            Ok(settings)
        })
        .await?;
    Ok(Json(SettingsView::from(&settings)))
}

#[derive(Debug, Serialize)]
pub struct TestResult {
    pub deliveries: Vec<Delivery>,
}

pub async fn test_notifications(State(state): State<AppState>, _admin: AdminOnly) -> ApiResult<Json<TestResult>> {
    let settings = state.db.call(|conn| Ok(notify::load(conn)?)).await?;
    let message = notify::Message {
        title: "SaveSync : notification de test".into(),
        body: format!(
            "Les alertes du serveur « {} » arrivent bien ici.",
            state.config.server_name
        ),
        urgent: false,
    };
    let deliveries = state.notifier.deliver_all(&settings, &message, false).await;
    if deliveries.is_empty() {
        return Err(ApiError::bad_request("aucun service de notification configuré"));
    }
    Ok(Json(TestResult { deliveries }))
}

pub async fn integrity_status(
    State(state): State<AppState>,
    _admin: AdminOnly,
) -> ApiResult<Json<super::admin::IntegrityStatus>> {
    let (schedule, last) = state
        .db
        .call(|conn| Ok((integrity::schedule(conn)?, integrity::last_report(conn)?)))
        .await?;
    Ok(Json(super::admin::IntegrityStatus {
        schedule,
        last,
        running: state.integrity.progress(),
    }))
}

pub async fn integrity_run(State(state): State<AppState>, _admin: AdminOnly) -> ApiResult<StatusCode> {
    let started = UnixMillis::now();
    if !state.integrity.try_start(started) {
        return Err(ApiError::bad_request("un contrôle d'intégrité est déjà en cours"));
    }
    let background = state.clone();
    tokio::spawn(async move {
        if let Err(e) = integrity::run_started(&background, Actor::Admin, started).await {
            tracing::warn!("contrôle d'intégrité : {e:?}");
        }
    });
    Ok(StatusCode::ACCEPTED)
}

fn zip_response(receiver: mpsc::Receiver<io::Result<Bytes>>, file_name: &str) -> Response {
    let mut response = Response::new(Body::from_stream(ReceiverStream::new(receiver)));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/zip"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(value) = HeaderValue::from_str(&format!("attachment; filename=\"{file_name}\"")) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    response
}

/// Sans verrou : un téléchargement lent ne bloque pas le ménage ; un blob disparu entre-temps coupe l'archive.
pub async fn export_readable(State(state): State<AppState>, _admin: AdminOnly) -> ApiResult<Response> {
    let heads = state
        .db
        .call(|conn| {
            let games = repo::list_games(conn, DEFAULT_USER_ID)?;
            Ok(games
                .into_iter()
                .filter_map(|g| Some((g.name, g.key, g.head?.manifest_sha256)))
                .collect::<Vec<_>>())
        })
        .await?;
    let count = heads.len();
    let store = state.blobs.clone();
    let games = tokio::task::spawn_blocking(move || archive::load_readable(&store, heads))
        .await
        .map_err(|e| ApiError::internal("export", e))?
        .map_err(|e| ApiError::internal("export", e))?;
    state
        .db
        .call(move |conn| {
            let detail = format!("export lisible : {count} jeu(x)");
            Ok(audit::record(conn, Actor::Admin, "export", None, Some(&detail))?)
        })
        .await?;
    let (sender, receiver) = mpsc::channel::<io::Result<Bytes>>(8);
    let store = state.blobs.clone();
    let server_name = state.config.server_name.clone();
    tokio::task::spawn_blocking(move || {
        if let Err(e) = archive::write_readable(&store, &games, &server_name, ChannelWriter::new(sender.clone())) {
            tracing::warn!("export interrompu : {e}");
            let _ = sender.blocking_send(Err(e));
        }
    });
    let name = archive::default_export_name(UnixMillis::now(), "sauvegardes");
    Ok(zip_response(receiver, &name.to_string_lossy()))
}

pub async fn export_archive(State(state): State<AppState>, _admin: AdminOnly) -> ApiResult<Response> {
    let server_name = state.config.server_name.clone();
    let index = state
        .db
        .call(move |conn| {
            let index = archive::collect_index(conn, &server_name)?;
            let detail = format!(
                "archive complète : {} jeu(x), {} fichier(s)",
                index.games.len(),
                index.blobs.len()
            );
            audit::record(conn, Actor::Admin, "export", None, Some(&detail))?;
            Ok(index)
        })
        .await?;
    let (sender, receiver) = mpsc::channel::<io::Result<Bytes>>(8);
    let store = state.blobs.clone();
    tokio::task::spawn_blocking(move || {
        if let Err(e) = archive::write_full(&store, &index, ChannelWriter::new(sender.clone())) {
            tracing::warn!("export interrompu : {e}");
            let _ = sender.blocking_send(Err(e));
        }
    });
    let name = archive::default_export_name(UnixMillis::now(), "archive");
    Ok(zip_response(receiver, &name.to_string_lossy()))
}
