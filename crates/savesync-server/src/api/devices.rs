use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use savesync_core::api::DeviceList;
use savesync_core::ids::DeviceId;

use super::parse_id;
use crate::auth::Principal;
use crate::error::{ApiError, ApiResult};
use crate::repo;
use crate::state::AppState;

pub async fn list(State(state): State<AppState>, principal: Principal) -> ApiResult<Json<DeviceList>> {
    let devices = state
        .db
        .call(move |conn| Ok(repo::list_devices(conn, principal.user_id(), principal.device())?))
        .await?;
    Ok(Json(DeviceList { devices }))
}

pub async fn revoke(
    State(state): State<AppState>,
    principal: Principal,
    Path(device_id): Path<String>,
) -> ApiResult<StatusCode> {
    let id: DeviceId = parse_id(&device_id, "identifiant d'appareil")?;
    let revoked = state
        .db
        .call(move |conn| Ok(repo::revoke_device(conn, principal.user_id(), &id)?))
        .await?;
    if !revoked {
        return Err(ApiError::not_found("appareil inconnu ou déjà retiré"));
    }
    tracing::info!("appareil {id} retiré");
    Ok(StatusCode::NO_CONTENT)
}
