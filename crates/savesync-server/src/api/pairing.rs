use axum::Json;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use rusqlite::{Connection, OptionalExtension, params};
use savesync_core::api::{
    self, ErrorCode, PairConfirmRequest, PairRequest, PairResponse, PairStatus, PairingRequestInfo, PairingRequestList,
    ServerEvent,
};
use savesync_core::ids::{DeviceId, PairingRequestId};
use savesync_core::pairing::{DeviceToken, PairingNonce, VerificationCode};
use savesync_core::time::UnixMillis;

use super::{ApiJson, json_response, parse_id};
use crate::audit;
use crate::auth::Principal;
use crate::error::{ApiError, ApiResult};
use crate::repo::{self, clean_display_name, enum_to_text, immediate};
use crate::state::AppState;
use crate::tls::ClientAddr;

const MAX_OPEN_REQUESTS: i64 = 50;
const MAX_APP_VERSION_LEN: usize = 64;

pub async fn create(
    State(state): State<AppState>,
    ConnectInfo(ClientAddr(peer)): ConnectInfo<ClientAddr>,
    ApiJson(request): ApiJson<PairRequest>,
) -> ApiResult<Response> {
    if !state.pair_limiter.check(peer.ip()) {
        return Err(ApiError::new(
            ErrorCode::RateLimited,
            "trop de demandes d'appairage, réessayez plus tard",
        ));
    }
    let device_name =
        clean_display_name(&request.device_name).ok_or_else(|| ApiError::bad_request("nom d'appareil invalide"))?;
    let app_version = request.app_version.trim().to_owned();
    if app_version.len() > MAX_APP_VERSION_LEN || app_version.chars().any(char::is_control) {
        return Err(ApiError::bad_request("version de l'app invalide"));
    }
    let server_nonce = PairingNonce::generate().map_err(|e| ApiError::internal("aléa du système", e))?;
    let id = PairingRequestId::generate();
    let now = UnixMillis::now();
    let expires = UnixMillis(now.0 + api::PAIRING_TTL_MS);
    let platform = enum_to_text(&request.platform);
    let commitment = request.nonce_commitment.to_hex();
    state
        .db
        .call(move |conn| {
            let tx = immediate(conn)?;
            let open: i64 = tx.query_row(
                "SELECT COUNT(*) FROM pairing_requests \
                 WHERE status IN ('awaiting_confirmation', 'pending') AND expires_at_ms > ?1",
                [now.0],
                |row| row.get(0),
            )?;
            if open >= MAX_OPEN_REQUESTS {
                return Err(ApiError::new(
                    ErrorCode::RateLimited,
                    "trop de demandes d'appairage en cours",
                ));
            }
            tx.execute(
                "INSERT INTO pairing_requests (id, user_id, device_name, platform, app_version, nonce_commitment, \
                 server_nonce, status, remote_addr, created_at_ms, expires_at_ms) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'awaiting_confirmation', ?8, ?9, ?10)",
                params![
                    id.to_string(),
                    crate::db::DEFAULT_USER_ID,
                    device_name,
                    platform,
                    app_version,
                    commitment,
                    server_nonce.to_string(),
                    peer.ip().to_string(),
                    now.0,
                    expires.0
                ],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await?;
    tracing::info!("demande d'appairage reçue de {peer}");
    Ok(json_response(
        StatusCode::CREATED,
        &PairResponse {
            request_id: id,
            server_nonce,
            expires_at_ms: expires,
        },
    ))
}

struct RequestRow {
    status: String,
    expires_at_ms: i64,
    nonce_commitment: String,
    server_nonce: String,
    device_id: Option<String>,
    device_name: String,
}

fn load(conn: &Connection, id: &PairingRequestId) -> rusqlite::Result<Option<RequestRow>> {
    conn.query_row(
        "SELECT status, expires_at_ms, nonce_commitment, server_nonce, device_id, device_name \
         FROM pairing_requests WHERE id = ?1",
        [id.to_string()],
        |row| {
            Ok(RequestRow {
                status: row.get(0)?,
                expires_at_ms: row.get(1)?,
                nonce_commitment: row.get(2)?,
                server_nonce: row.get(3)?,
                device_id: row.get(4)?,
                device_name: row.get(5)?,
            })
        },
    )
    .optional()
}

fn set_status(conn: &Connection, id: &PairingRequestId, status: &str) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE pairing_requests SET status = ?1 WHERE id = ?2",
        params![status, id.to_string()],
    )?;
    Ok(())
}

pub async fn confirm(
    State(state): State<AppState>,
    Path(request_id): Path<String>,
    ApiJson(request): ApiJson<PairConfirmRequest>,
) -> ApiResult<Json<PairStatus>> {
    let id: PairingRequestId = parse_id(&request_id, "identifiant de demande")?;
    let fingerprint = state.fingerprint;
    let (status, info) = state
        .db
        .call(move |conn| {
            let tx = immediate(conn)?;
            let row = load(&tx, &id)?.ok_or_else(|| ApiError::not_found("demande d'appairage inconnue"))?;
            let now = UnixMillis::now().0;
            if row.status != "awaiting_confirmation" {
                return Err(ApiError::new(
                    ErrorCode::PairingInvalid,
                    "étape d'appairage dans le désordre",
                ));
            }
            if row.expires_at_ms <= now {
                return Err(ApiError::new(ErrorCode::PairingExpired, "demande d'appairage expirée"));
            }
            let commitment: savesync_core::Sha256 = row
                .nonce_commitment
                .parse()
                .map_err(|e| ApiError::internal("appairage", e))?;
            if !request.client_nonce.matches_commitment(&commitment) {
                set_status(&tx, &id, "failed")?;
                tx.commit()?;
                tracing::warn!("appairage refusé : le nonce révélé ne correspond pas à l'engagement");
                return Err(ApiError::new(
                    ErrorCode::PairingInvalid,
                    "nonce différent de l'engagement",
                ));
            }
            let server_nonce: PairingNonce = row
                .server_nonce
                .parse()
                .map_err(|e| ApiError::internal("appairage", e))?;
            let code = VerificationCode::derive(&fingerprint, &request.client_nonce, &server_nonce);
            tx.execute(
                "UPDATE pairing_requests SET status = 'pending', client_nonce = ?1, verification_code = ?2 \
                 WHERE id = ?3",
                params![request.client_nonce.to_string(), code.to_string(), id.to_string()],
            )?;
            let info = pending_info(&tx, &id)?;
            tx.commit()?;
            Ok((
                PairStatus::Pending {
                    expires_at_ms: UnixMillis(row.expires_at_ms),
                },
                info,
            ))
        })
        .await?;
    if let Some(request) = info {
        state.events.publish(ServerEvent::PairingRequested { request });
    }
    Ok(Json(status))
}

fn info_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PairingRequestInfo> {
    let platform: String = row.get(2)?;
    Ok(PairingRequestInfo {
        id: repo::parse_col(row, 0)?,
        device_name: row.get(1)?,
        platform: repo::enum_from_text(&platform)?,
        app_version: row.get(3)?,
        verification_code: repo::parse_col(row, 4)?,
        created_at_ms: UnixMillis(row.get(5)?),
        expires_at_ms: UnixMillis(row.get(6)?),
    })
}

const INFO_COLUMNS: &str = "id, device_name, platform, app_version, verification_code, created_at_ms, expires_at_ms";

fn pending_info(conn: &Connection, id: &PairingRequestId) -> rusqlite::Result<Option<PairingRequestInfo>> {
    conn.query_row(
        &format!("SELECT {INFO_COLUMNS} FROM pairing_requests WHERE id = ?1 AND status = 'pending'"),
        [id.to_string()],
        info_from_row,
    )
    .optional()
}

pub async fn status(State(state): State<AppState>, Path(request_id): Path<String>) -> ApiResult<Json<PairStatus>> {
    let id: PairingRequestId = parse_id(&request_id, "identifiant de demande")?;
    let status = state
        .db
        .call(move |conn| {
            let tx = immediate(conn)?;
            let row = load(&tx, &id)?.ok_or_else(|| ApiError::not_found("demande d'appairage inconnue"))?;
            let now = UnixMillis::now().0;
            let alive = row.expires_at_ms > now;
            let expires_at_ms = UnixMillis(row.expires_at_ms);
            let status = match row.status.as_str() {
                "awaiting_confirmation" if alive => PairStatus::AwaitingConfirmation { expires_at_ms },
                "pending" if alive => PairStatus::Pending { expires_at_ms },
                "approved" if alive => {
                    let device_id: DeviceId = row
                        .device_id
                        .as_deref()
                        .and_then(|text| text.parse().ok())
                        .ok_or_else(|| ApiError::internal("appairage", "appareil absent"))?;
                    let token = DeviceToken::generate().map_err(|e| ApiError::internal("aléa du système", e))?;
                    let changed = tx.execute(
                        "UPDATE devices SET token_hash = ?1 \
                         WHERE id = ?2 AND token_hash IS NULL AND revoked_at_ms IS NULL",
                        params![token.hash().to_hex(), device_id.to_string()],
                    )?;
                    set_status(&tx, &id, "delivered")?;
                    if changed == 1 {
                        tracing::info!("appareil « {} » relié", row.device_name);
                        PairStatus::Approved { device_id, token }
                    } else {
                        PairStatus::Expired
                    }
                }
                "rejected" | "failed" => PairStatus::Rejected,
                _ => PairStatus::Expired,
            };
            tx.commit()?;
            Ok(status)
        })
        .await?;
    if matches!(status, PairStatus::Approved { .. }) {
        state.events.publish(ServerEvent::DevicesChanged);
    }
    Ok(Json(status))
}

pub async fn list(State(state): State<AppState>, principal: Principal) -> ApiResult<Json<PairingRequestList>> {
    let user_id = principal.user_id();
    let requests = state
        .db
        .call(move |conn| {
            let mut statement = conn.prepare(&format!(
                "SELECT {INFO_COLUMNS} FROM pairing_requests \
                 WHERE user_id = ?1 AND status = 'pending' AND expires_at_ms > ?2 ORDER BY created_at_ms"
            ))?;
            let rows = statement
                .query_map(params![user_id, UnixMillis::now().0], info_from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .await?;
    Ok(Json(PairingRequestList { requests }))
}

pub async fn approve(
    State(state): State<AppState>,
    principal: Principal,
    Path(request_id): Path<String>,
) -> ApiResult<StatusCode> {
    let id: PairingRequestId = parse_id(&request_id, "identifiant de demande")?;
    let user_id = principal.user_id();
    state
        .db
        .call(move |conn| {
            let tx = immediate(conn)?;
            let (status, expires_at_ms, name, platform, app_version): (String, i64, String, String, String) = tx
                .query_row(
                    "SELECT status, expires_at_ms, device_name, platform, app_version FROM pairing_requests \
                     WHERE id = ?1 AND user_id = ?2",
                    params![id.to_string(), user_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
                )
                .optional()?
                .ok_or_else(|| ApiError::not_found("demande d'appairage inconnue"))?;
            let now = UnixMillis::now().0;
            if status != "pending" {
                return Err(ApiError::not_found(
                    "demande d'appairage déjà traitée ou pas encore confirmée",
                ));
            }
            if expires_at_ms <= now {
                return Err(ApiError::new(ErrorCode::PairingExpired, "demande d'appairage expirée"));
            }
            let device_id = DeviceId::generate();
            tx.execute(
                "INSERT INTO devices (id, user_id, name, platform, app_version, paired_at_ms) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![device_id.to_string(), user_id, name, platform, app_version, now],
            )?;
            // L'app a de nouveau la durée de validité complète pour venir chercher son jeton.
            tx.execute(
                "UPDATE pairing_requests SET status = 'approved', device_id = ?1, expires_at_ms = ?2 WHERE id = ?3",
                params![device_id.to_string(), now + api::PAIRING_TTL_MS, id.to_string()],
            )?;
            audit::record(&tx, principal.into(), "pairing_approved", Some(&name), None)?;
            tx.commit()?;
            tracing::info!("appairage de « {name} » approuvé");
            Ok(())
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn reject(
    State(state): State<AppState>,
    principal: Principal,
    Path(request_id): Path<String>,
) -> ApiResult<StatusCode> {
    let id: PairingRequestId = parse_id(&request_id, "identifiant de demande")?;
    let user_id = principal.user_id();
    state
        .db
        .call(move |conn| {
            let name: Option<String> = conn
                .query_row(
                    "SELECT device_name FROM pairing_requests WHERE id = ?1",
                    [id.to_string()],
                    |row| row.get(0),
                )
                .optional()?;
            let changed = conn.execute(
                "UPDATE pairing_requests SET status = 'rejected' \
                 WHERE id = ?1 AND user_id = ?2 AND status IN ('awaiting_confirmation', 'pending')",
                params![id.to_string(), user_id],
            )?;
            if changed == 0 {
                return Err(ApiError::not_found("demande d'appairage inconnue ou déjà traitée"));
            }
            audit::record(conn, principal.into(), "pairing_rejected", name.as_deref(), None)?;
            tracing::info!("demande d'appairage refusée");
            Ok(())
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// N'écrit rien s'il n'y a rien à supprimer : les disques peuvent dormir.
pub fn cleanup(conn: &mut Connection) -> rusqlite::Result<usize> {
    let now = UnixMillis::now().0;
    let old_requests = now - 24 * 3600 * 1000;
    let stale_devices = now - 2 * api::PAIRING_TTL_MS;
    let (requests, devices): (i64, i64) = conn.query_row(
        "SELECT (SELECT COUNT(*) FROM pairing_requests WHERE expires_at_ms < ?1), \
                (SELECT COUNT(*) FROM devices WHERE token_hash IS NULL AND revoked_at_ms IS NULL \
                 AND paired_at_ms < ?2)",
        params![old_requests, stale_devices],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if requests + devices == 0 {
        return Ok(0);
    }
    let tx = immediate(conn)?;
    let mut removed = tx.execute("DELETE FROM pairing_requests WHERE expires_at_ms < ?1", [old_requests])?;
    removed += tx.execute(
        "DELETE FROM devices WHERE token_hash IS NULL AND revoked_at_ms IS NULL AND paired_at_ms < ?1",
        [stale_devices],
    )?;
    tx.commit()?;
    Ok(removed)
}
