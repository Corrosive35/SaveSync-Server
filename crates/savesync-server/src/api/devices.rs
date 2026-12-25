use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use savesync_core::api::DeviceList;
use savesync_core::ids::DeviceId;

use super::parse_id;
use crate::audit;
use crate::auth::Principal;
use crate::error::{ApiError, ApiResult};
use crate::locations;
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
    if principal.device().is_some_and(|own| own != id) {
        return Err(ApiError::forbidden(
            "un appareil ne peut retirer que lui-même ; les autres se retirent dans l'interface web",
        ));
    }
    let revoked = state
        .db
        .call(move |conn| {
            let tx = repo::immediate(conn)?;
            let name: Option<String> = tx
                .query_row("SELECT name FROM devices WHERE id = ?1", [id.to_string()], |row| {
                    row.get(0)
                })
                .ok();
            let revoked = repo::revoke_device(&tx, principal.user_id(), &id)?;
            let mut unconfirmed = 0;
            if revoked {
                unconfirmed = locations::forget_device(&tx, &id)?;
                let detail = (unconfirmed > 0).then(|| {
                    format!("{unconfirmed} emplacement(s) qu'il était seul à confirmer redeviennent à confirmer")
                });
                audit::record(
                    &tx,
                    principal.into(),
                    "device_revoked",
                    name.as_deref(),
                    detail.as_deref(),
                )?;
            }
            tx.commit()?;
            Ok((revoked, unconfirmed))
        })
        .await?;
    let (revoked, unconfirmed) = revoked;
    if !revoked {
        return Err(ApiError::not_found("appareil inconnu ou déjà retiré"));
    }
    state.events.access_revoked();
    state.events.publish(savesync_core::api::ServerEvent::DevicesChanged);
    if unconfirmed > 0 {
        state.events.publish(savesync_core::api::ServerEvent::GamesChanged);
    }
    tracing::info!("appareil {id} retiré");
    Ok(StatusCode::NO_CONTENT)
}
