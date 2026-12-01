use axum::Json;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::Response;
use rusqlite::{Connection, params};
use savesync_core::api::{ErrorCode, InviteRequest, InviteResponse, ServerEvent};
use savesync_core::ids::DeviceId;
use savesync_core::invite::{INVITE_TTL_MS, InviteCode, InviteKey, InviteLink, proofs_match};
use savesync_core::pairing::DeviceToken;
use savesync_core::time::UnixMillis;
use serde::{Deserialize, Serialize};

use super::{ApiJson, json_response, parse_id};
use crate::audit::{self, Actor};
use crate::auth::AdminOnly;
use crate::error::{ApiError, ApiResult};
use crate::repo::{clean_display_name, enum_to_text, immediate};
use crate::state::AppState;
use crate::tls::ClientAddr;

pub const INVITATIONS: &str = "/admin/api/invitations";
pub const INVITATION: &str = "/admin/api/invitations/{id}";

const MAX_ACTIVE: i64 = 20;
/// Un essai raté ne dit pas quelle invitation il visait : il compte contre toutes celles en cours.
pub const MAX_FAILED_ATTEMPTS: i64 = 10;
const MAX_APP_VERSION_LEN: usize = 64;
const KEEP_FINISHED_MS: i64 = 7 * 24 * 3600 * 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvitationCreated {
    pub id: String,
    pub code: String,
    pub link: String,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvitationInfo {
    pub id: String,
    pub status: String,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
    pub used_at_ms: Option<i64>,
    pub device_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvitationList {
    pub invitations: Vec<InvitationInfo>,
}

/// L'adresse par laquelle l'administration joint le serveur est la meilleure que l'on puisse proposer à l'appareil.
fn seen_address(headers: &HeaderMap, uri: &Uri) -> Option<String> {
    headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
        .or_else(|| uri.authority().map(ToString::to_string))
        .filter(|address| InviteLink::valid_server(address))
}

pub async fn create(
    State(state): State<AppState>,
    _admin: AdminOnly,
    headers: HeaderMap,
    uri: Uri,
) -> ApiResult<Response> {
    let code = InviteCode::generate().map_err(|e| ApiError::internal("aléa du système", e))?;
    let server_id = state.server_id;
    let derive = code.clone();
    let key = tokio::task::spawn_blocking(move || derive.derive_key(&server_id))
        .await
        .map_err(|e| ApiError::internal("invitation", e))?;
    let id = uuid::Uuid::new_v4().to_string();
    let now = UnixMillis::now().0;
    let expires_at_ms = now + INVITE_TTL_MS;
    let row_id = id.clone();
    state
        .db
        .call(move |conn| {
            let tx = immediate(conn)?;
            let active: i64 = tx.query_row(
                "SELECT COUNT(*) FROM invitations WHERE status = 'active' AND expires_at_ms > ?1",
                [now],
                |row| row.get(0),
            )?;
            if active >= MAX_ACTIVE {
                return Err(ApiError::new(
                    ErrorCode::RateLimited,
                    "trop d'invitations en cours : révoquez-en une",
                ));
            }
            tx.execute(
                "INSERT INTO invitations (id, user_id, invite_key, status, created_at_ms, expires_at_ms) \
                 VALUES (?1, ?2, ?3, 'active', ?4, ?5)",
                params![
                    row_id,
                    crate::db::DEFAULT_USER_ID,
                    hex::encode(key.as_bytes()),
                    now,
                    expires_at_ms
                ],
            )?;
            audit::record(&tx, Actor::Admin, "invitation_created", None, None)?;
            tx.commit()?;
            Ok(())
        })
        .await?;
    let link = InviteLink {
        server: seen_address(&headers, &uri),
        fingerprint: state.fingerprint,
        code: code.clone(),
    };
    tracing::info!("invitation créée (expire dans 24 h)");
    Ok(json_response(
        StatusCode::CREATED,
        &InvitationCreated {
            id,
            code: code.grouped(),
            link: link.to_string(),
            expires_at_ms,
        },
    ))
}

pub async fn list(State(state): State<AppState>, _admin: AdminOnly) -> ApiResult<Json<InvitationList>> {
    let invitations = state
        .db
        .call(|conn| {
            let now = UnixMillis::now().0;
            let mut statement = conn.prepare(
                "SELECT id, status, created_at_ms, expires_at_ms, used_at_ms, device_name FROM invitations \
                 WHERE (status = 'active' AND expires_at_ms > ?1) OR (status = 'used' AND used_at_ms > ?2) \
                 ORDER BY created_at_ms DESC",
            )?;
            let rows = statement
                .query_map(params![now, now - INVITE_TTL_MS], |row| {
                    Ok(InvitationInfo {
                        id: row.get(0)?,
                        status: row.get(1)?,
                        created_at_ms: row.get(2)?,
                        expires_at_ms: row.get(3)?,
                        used_at_ms: row.get(4)?,
                        device_name: row.get(5)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .await?;
    Ok(Json(InvitationList { invitations }))
}

pub async fn revoke(State(state): State<AppState>, _admin: AdminOnly, Path(id): Path<String>) -> ApiResult<StatusCode> {
    let id: uuid::Uuid = parse_id(&id, "identifiant d'invitation")?;
    state
        .db
        .call(move |conn| {
            let changed = conn.execute(
                "UPDATE invitations SET status = 'revoked' WHERE id = ?1 AND status = 'active'",
                [id.to_string()],
            )?;
            if changed == 0 {
                return Err(ApiError::not_found("invitation inconnue ou déjà terminée"));
            }
            audit::record(conn, Actor::Admin, "invitation_revoked", None, None)?;
            Ok(())
        })
        .await?;
    tracing::info!("invitation révoquée");
    Ok(StatusCode::NO_CONTENT)
}

struct Active {
    id: String,
    key: InviteKey,
}

fn active(conn: &Connection, now: i64) -> ApiResult<Vec<Active>> {
    let mut statement = conn.prepare(
        "SELECT id, invite_key FROM invitations \
         WHERE status = 'active' AND expires_at_ms > ?1 AND failed_attempts < ?2",
    )?;
    let rows = statement
        .query_map(params![now, MAX_FAILED_ATTEMPTS], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(|(id, key)| {
            let mut bytes = [0u8; 32];
            hex::decode_to_slice(&key, &mut bytes).map_err(|e| ApiError::internal("invitation", e))?;
            Ok(Active {
                id,
                key: InviteKey::from_bytes(bytes),
            })
        })
        .collect()
}

fn refused() -> ApiError {
    ApiError::new(
        ErrorCode::PairingRejected,
        "invitation inconnue, expirée, révoquée ou déjà utilisée",
    )
}

pub async fn accept(
    State(state): State<AppState>,
    ConnectInfo(ClientAddr(peer)): ConnectInfo<ClientAddr>,
    ApiJson(request): ApiJson<InviteRequest>,
) -> ApiResult<Json<InviteResponse>> {
    if !state.invite_limiter.check(peer.ip()) {
        return Err(ApiError::new(
            ErrorCode::RateLimited,
            "trop d'essais d'invitation, réessayez plus tard",
        ));
    }
    let device_name =
        clean_display_name(&request.device_name).ok_or_else(|| ApiError::bad_request("nom d'appareil invalide"))?;
    let app_version = request.app_version.trim().to_owned();
    if app_version.len() > MAX_APP_VERSION_LEN || app_version.chars().any(char::is_control) {
        return Err(ApiError::bad_request("version de l'app invalide"));
    }
    let token = DeviceToken::generate().map_err(|e| ApiError::internal("aléa du système", e))?;
    let device_id = DeviceId::generate();
    let fingerprint = state.fingerprint;
    let platform = enum_to_text(&request.platform);
    let address = peer.ip().to_string();
    let name = device_name.clone();
    let token_hash = token.hash().to_hex();
    let matched = state
        .db
        .call(move |conn| {
            let tx = immediate(conn)?;
            let now = UnixMillis::now().0;
            let expected_for = |key: &InviteKey| key.client_proof(&fingerprint, &request.client_nonce);
            let candidates = active(&tx, now)?;
            let mut matched = None;
            for candidate in &candidates {
                if proofs_match(&expected_for(&candidate.key), &request.proof) {
                    matched = Some(candidate);
                }
            }
            let Some(invitation) = matched else {
                tx.execute(
                    "UPDATE invitations SET failed_attempts = failed_attempts + 1 \
                     WHERE status = 'active' AND expires_at_ms > ?1",
                    [now],
                )?;
                tx.execute(
                    "UPDATE invitations SET status = 'exhausted' WHERE status = 'active' AND failed_attempts >= ?1",
                    [MAX_FAILED_ATTEMPTS],
                )?;
                audit::record(&tx, Actor::System, "invitation_failed", Some(&address), None)?;
                tx.commit()?;
                return Ok(None);
            };
            let changed = tx.execute(
                "UPDATE invitations SET status = 'used', used_at_ms = ?1, device_id = ?2, device_name = ?3 \
                 WHERE id = ?4 AND status = 'active'",
                params![now, device_id.to_string(), name, invitation.id],
            )?;
            if changed != 1 {
                return Ok(None);
            }
            tx.execute(
                "INSERT INTO devices (id, user_id, name, platform, app_version, token_hash, paired_at_ms) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    device_id.to_string(),
                    crate::db::DEFAULT_USER_ID,
                    name,
                    platform,
                    app_version,
                    token_hash,
                    now
                ],
            )?;
            audit::record(&tx, Actor::Device(device_id), "invitation_used", Some(&name), None)?;
            tx.commit()?;
            Ok(Some(invitation.key.server_proof(
                &fingerprint,
                &request.client_nonce,
                &device_id,
            )))
        })
        .await?;
    let Some(server_proof) = matched else {
        tracing::warn!("invitation refusée ({peer})");
        return Err(refused());
    };
    tracing::info!("appareil « {device_name} » relié par invitation");
    state.events.publish(ServerEvent::DevicesChanged);
    Ok(Json(InviteResponse {
        device_id,
        token,
        server_proof,
    }))
}

/// N'écrit rien s'il n'y a rien à supprimer : les disques peuvent dormir.
pub fn cleanup(conn: &Connection) -> rusqlite::Result<usize> {
    let before = UnixMillis::now().0 - KEEP_FINISHED_MS;
    let old: i64 = conn.query_row(
        "SELECT COUNT(*) FROM invitations WHERE expires_at_ms < ?1",
        [before],
        |row| row.get(0),
    )?;
    if old == 0 {
        return Ok(0);
    }
    conn.execute("DELETE FROM invitations WHERE expires_at_ms < ?1", [before])
}
