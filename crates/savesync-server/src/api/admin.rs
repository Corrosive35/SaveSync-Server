use axum::Json;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use savesync_core::api::{ErrorCode, ServerInfo};
use serde::{Deserialize, Serialize};

use super::ApiJson;
use crate::auth::{self, AdminOnly, SESSION_COOKIE, SESSION_TTL_MS};
use crate::db::{self, meta_keys};
use crate::error::{ApiError, ApiResult};
use crate::maintenance::{self, GcReport};
use crate::repo;
use crate::state::AppState;
use crate::tls::ClientAddr;

pub const LOGIN: &str = "/admin/login";
pub const LOGOUT: &str = "/admin/logout";
pub const STATUS: &str = "/admin/api/status";
pub const SETTINGS: &str = "/admin/api/settings";
pub const GC: &str = "/admin/api/gc";

#[derive(Debug, Deserialize)]
pub struct LoginRequest {
    pub key: String,
}

pub async fn login(
    State(state): State<AppState>,
    ConnectInfo(ClientAddr(peer)): ConnectInfo<ClientAddr>,
    ApiJson(request): ApiJson<LoginRequest>,
) -> ApiResult<Response> {
    if !state.login_limiter.check(peer.ip()) {
        return Err(ApiError::new(
            ErrorCode::RateLimited,
            "trop d'essais, réessaie dans quelques minutes",
        ));
    }
    let token = state
        .db
        .call(move |conn| {
            if !auth::verify_admin_key(conn, &request.key)? {
                return Ok(None);
            }
            Ok(Some(auth::create_session(conn)?))
        })
        .await?;
    let Some(token) = token else {
        tracing::warn!("connexion à l'administration refusée ({peer})");
        return Err(ApiError::new(
            ErrorCode::Unauthorized,
            "clé d'administration incorrecte",
        ));
    };
    tracing::info!("connexion à l'administration ({peer})");
    let cookie = format!(
        "{SESSION_COOKIE}={token}; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age={}",
        SESSION_TTL_MS / 1000
    );
    let cookie = HeaderValue::from_str(&cookie).map_err(|e| ApiError::internal("cookie", e))?;
    Ok((StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)]).into_response())
}

pub async fn logout(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Response> {
    if let Some(token) = auth::session_cookie(&headers) {
        state
            .db
            .call(move |conn| Ok(auth::delete_session(conn, &token)?))
            .await?;
    }
    let cookie = format!("{SESSION_COOKIE}=; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age=0");
    let cookie = HeaderValue::from_str(&cookie).map_err(|e| ApiError::internal("cookie", e))?;
    Ok((StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)]).into_response())
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Storage {
    pub blob_count: u64,
    pub content_bytes: u64,
    pub stored_bytes: u64,
    pub free_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Status {
    pub server: ServerInfo,
    pub storage: Storage,
    pub game_count: u64,
    pub snapshot_count: u64,
    pub device_count: u64,
    pub default_keep_last: u32,
}

pub async fn status(State(state): State<AppState>, _admin: AdminOnly) -> ApiResult<Json<Status>> {
    let (blob_count, content_bytes, stored_bytes, game_count, snapshot_count, device_count, default_keep_last) = state
        .db
        .call(|conn| {
            let (blobs, content, stored): (i64, i64, i64) = conn.query_row(
                "SELECT COUNT(*), COALESCE(SUM(size), 0), COALESCE(SUM(stored_size), 0) FROM blobs",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            let count = |sql: &str| conn.query_row(sql, [], |row| row.get::<_, i64>(0));
            Ok((
                blobs,
                content,
                stored,
                count("SELECT COUNT(*) FROM games")?,
                count("SELECT COUNT(*) FROM snapshots")?,
                count("SELECT COUNT(*) FROM devices WHERE revoked_at_ms IS NULL AND token_hash IS NOT NULL")?,
                repo::default_keep_last(conn)?,
            ))
        })
        .await?;
    let as_u64 = |n: i64| u64::try_from(n).unwrap_or(0);
    let data_dir = state.config.data_dir.clone();
    let (free_bytes, total_bytes) =
        tokio::task::spawn_blocking(move || (fs4::available_space(&data_dir).ok(), fs4::total_space(&data_dir).ok()))
            .await
            .unwrap_or((None, None));
    Ok(Json(Status {
        server: state.server_info(),
        storage: Storage {
            blob_count: as_u64(blob_count),
            content_bytes: as_u64(content_bytes),
            stored_bytes: as_u64(stored_bytes),
            free_bytes,
            total_bytes,
        },
        game_count: as_u64(game_count),
        snapshot_count: as_u64(snapshot_count),
        device_count: as_u64(device_count),
        default_keep_last,
    }))
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Settings {
    pub default_keep_last: u32,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SettingsUpdated {
    pub default_keep_last: u32,
    pub deleted_snapshots: usize,
}

pub const MAX_KEEP_LAST: u32 = 1000;

pub async fn update_settings(
    State(state): State<AppState>,
    _admin: AdminOnly,
    ApiJson(settings): ApiJson<Settings>,
) -> ApiResult<Json<SettingsUpdated>> {
    let keep_last = settings.default_keep_last;
    if !(1..=MAX_KEEP_LAST).contains(&keep_last) {
        return Err(ApiError::bad_request(format!("entre 1 et {MAX_KEEP_LAST} versions")));
    }
    let deleted_snapshots = state
        .db
        .call(move |conn| {
            db::set_meta(conn, meta_keys::DEFAULT_KEEP_LAST, &keep_last.to_string())?;
            Ok(repo::apply_retention_all(conn)?)
        })
        .await?;
    tracing::info!("réglage : {keep_last} versions gardées par jeu ({deleted_snapshots} supprimée(s))");
    Ok(Json(SettingsUpdated {
        default_keep_last: keep_last,
        deleted_snapshots,
    }))
}

pub async fn run_gc(State(state): State<AppState>, _admin: AdminOnly) -> ApiResult<Json<GcReport>> {
    Ok(Json(maintenance::collect_garbage(&state).await?))
}
