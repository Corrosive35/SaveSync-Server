use axum::Json;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use savesync_core::api::{ErrorCode, ServerInfo};
use savesync_core::time::UnixMillis;
use serde::{Deserialize, Serialize};

use super::ApiJson;
use crate::audit::{self, Actor};
use crate::auth::{self, AdminOnly, SESSION_COOKIE, SESSION_TTL_MS};
use crate::error::{ApiError, ApiResult};
use crate::integrity::{self, Schedule};
use crate::maintenance::{self, GcReport};
use crate::retention::{self, MAX_KEEP_DAILY, MAX_KEEP_LAST, MAX_KEEP_WEEKLY, Policy};
use crate::state::AppState;
use crate::tls::ClientAddr;
use crate::trash;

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
            "trop d'essais, réessayez dans quelques minutes",
        ));
    }
    let address = peer.ip().to_string();
    let token = state
        .db
        .call(move |conn| {
            if !auth::verify_admin_key(conn, &request.key)? {
                audit::record(conn, Actor::Admin, "admin_login_failed", Some(&address), None)?;
                return Ok(None);
            }
            let token = auth::create_session(conn)?;
            audit::record(conn, Actor::Admin, "admin_login", Some(&address), None)?;
            Ok(Some(token))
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
        state.events.access_revoked();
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
pub struct TrashCounts {
    pub games: u64,
    pub snapshots: u64,
    pub days: i64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct IntegrityStatus {
    pub schedule: Schedule,
    pub last: Option<integrity::Report>,
    pub running: Option<integrity::Report>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Status {
    pub server: ServerInfo,
    pub storage: Storage,
    pub game_count: u64,
    pub snapshot_count: u64,
    pub device_count: u64,
    pub default_keep_last: u32,
    pub retention: Policy,
    pub trash: TrashCounts,
    pub integrity: IntegrityStatus,
    pub metrics_enabled: bool,
    pub event_clients: u64,
}

struct Counts {
    blobs: i64,
    content: i64,
    stored: i64,
    games: i64,
    snapshots: i64,
    devices: i64,
    trash_games: i64,
    trash_snapshots: i64,
    retention: Policy,
    schedule: Schedule,
    last: Option<integrity::Report>,
}

pub async fn status(State(state): State<AppState>, _admin: AdminOnly) -> ApiResult<Json<Status>> {
    let counts = state
        .db
        .call(|conn| {
            let (blobs, content, stored) = conn.query_row(
                "SELECT COUNT(*), COALESCE(SUM(size), 0), COALESCE(SUM(stored_size), 0) FROM blobs",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            let count = |sql: &str| conn.query_row(sql, [], |row| row.get::<_, i64>(0));
            Ok(Counts {
                blobs,
                content,
                stored,
                games: count("SELECT COUNT(*) FROM games WHERE deleted_at_ms IS NULL")?,
                snapshots: count(
                    "SELECT COUNT(*) FROM snapshots s JOIN games g ON g.id = s.game_id \
                     WHERE s.deleted_at_ms IS NULL AND g.deleted_at_ms IS NULL",
                )?,
                devices: count("SELECT COUNT(*) FROM devices WHERE revoked_at_ms IS NULL AND token_hash IS NOT NULL")?,
                trash_games: count("SELECT COUNT(*) FROM games WHERE deleted_at_ms IS NOT NULL")?,
                trash_snapshots: count(
                    "SELECT COUNT(*) FROM snapshots s JOIN games g ON g.id = s.game_id \
                     WHERE s.deleted_at_ms IS NOT NULL AND g.deleted_at_ms IS NULL",
                )?,
                retention: retention::global_policy(conn)?,
                schedule: integrity::schedule(conn)?,
                last: integrity::last_report(conn)?,
            })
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
            blob_count: as_u64(counts.blobs),
            content_bytes: as_u64(counts.content),
            stored_bytes: as_u64(counts.stored),
            free_bytes,
            total_bytes,
        },
        game_count: as_u64(counts.games),
        snapshot_count: as_u64(counts.snapshots),
        device_count: as_u64(counts.devices),
        default_keep_last: counts.retention.keep_last,
        retention: counts.retention,
        trash: TrashCounts {
            games: as_u64(counts.trash_games),
            snapshots: as_u64(counts.trash_snapshots),
            days: trash::TRASH_DAYS,
        },
        integrity: IntegrityStatus {
            schedule: counts.schedule,
            last: counts.last,
            running: state.integrity.progress(),
        },
        metrics_enabled: state.config.metrics_token.is_some(),
        event_clients: state.events.clients(),
    }))
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub default_keep_last: Option<u32>,
    #[serde(default)]
    pub keep_daily: Option<u32>,
    #[serde(default)]
    pub keep_weekly: Option<u32>,
    #[serde(default)]
    pub integrity_schedule: Option<Schedule>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SettingsUpdated {
    pub default_keep_last: u32,
    pub retention: Policy,
    pub integrity_schedule: Schedule,
    pub deleted_snapshots: usize,
}

fn check_range(value: Option<u32>, min: u32, max: u32, what: &str) -> ApiResult<()> {
    match value {
        Some(n) if !(min..=max).contains(&n) => Err(ApiError::bad_request(format!("{what} : entre {min} et {max}"))),
        _ => Ok(()),
    }
}

pub async fn update_settings(
    State(state): State<AppState>,
    _admin: AdminOnly,
    ApiJson(settings): ApiJson<Settings>,
) -> ApiResult<Json<SettingsUpdated>> {
    check_range(settings.default_keep_last, 1, MAX_KEEP_LAST, "versions à garder")?;
    check_range(settings.keep_daily, 0, MAX_KEEP_DAILY, "jours")?;
    check_range(settings.keep_weekly, 0, MAX_KEEP_WEEKLY, "semaines")?;
    let updated = state
        .db
        .call(move |conn| {
            let before = retention::global_policy(conn)?;
            let policy = Policy {
                keep_last: settings.default_keep_last.unwrap_or(before.keep_last),
                keep_daily: settings.keep_daily.unwrap_or(before.keep_daily),
                keep_weekly: settings.keep_weekly.unwrap_or(before.keep_weekly),
            };
            let schedule_before = integrity::schedule(conn)?;
            let schedule = settings.integrity_schedule.unwrap_or(schedule_before);
            let mut changes = Vec::new();
            if policy != before {
                retention::set_global_policy(conn, policy)?;
                changes.push(format!(
                    "rétention : {} dernières, 1 par jour sur {} jour(s), 1 par semaine sur {} semaine(s)",
                    policy.keep_last, policy.keep_daily, policy.keep_weekly
                ));
            }
            if schedule != schedule_before {
                integrity::set_schedule(conn, schedule)?;
                changes.push(format!(
                    "contrôle d'intégrité : {}",
                    match schedule {
                        Schedule::Off => "désactivé",
                        Schedule::Weekly => "chaque semaine",
                        Schedule::Monthly => "chaque mois",
                    }
                ));
            }
            if !changes.is_empty() {
                audit::record(conn, Actor::Admin, "settings_changed", None, Some(&changes.join(" ; ")))?;
            }
            let deleted_snapshots = retention::apply_all(conn, UnixMillis::now())?;
            Ok(SettingsUpdated {
                default_keep_last: policy.keep_last,
                retention: policy,
                integrity_schedule: schedule,
                deleted_snapshots,
            })
        })
        .await?;
    tracing::info!(
        "réglages : rétention {:?}, contrôle {:?} ({} version(s) supprimée(s))",
        updated.retention,
        updated.integrity_schedule,
        updated.deleted_snapshots
    );
    Ok(Json(updated))
}

pub async fn run_gc(State(state): State<AppState>, _admin: AdminOnly) -> ApiResult<Json<GcReport>> {
    Ok(Json(maintenance::collect_garbage(&state).await?))
}
