use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use savesync_core::api::ServerInfo;

use crate::auth::{self, Principal};
use crate::error::{ApiError, ApiResult};
use crate::metrics;
use crate::state::AppState;

pub const METRICS: &str = "/metrics";

pub async fn healthz(State(state): State<AppState>) -> Response {
    let alive = state
        .db
        .call(|conn| Ok(conn.query_row("SELECT 1", [], |row| row.get::<_, i64>(0))?))
        .await;
    match alive {
        Ok(_) => ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], "ok").into_response(),
        Err(_) => (StatusCode::SERVICE_UNAVAILABLE, "base de données indisponible").into_response(),
    }
}

pub async fn info(State(state): State<AppState>) -> Json<ServerInfo> {
    Json(state.server_info())
}

pub async fn metrics(State(state): State<AppState>, method: Method, headers: HeaderMap) -> ApiResult<Response> {
    let Some(expected) = state.config.metrics_token.clone() else {
        return Err(ApiError::not_found("route inconnue"));
    };
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, token)| token.trim());
    let allowed = match bearer {
        Some(token) if auth::constant_time_eq(token.as_bytes(), expected.as_bytes()) => true,
        _ => matches!(
            auth::authenticate(&headers, &method, &state).await,
            Ok(Principal::Admin)
        ),
    };
    if !allowed {
        return Err(ApiError::unauthorized());
    }
    let body = metrics::render(&state).await?;
    Ok((
        [(header::CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8")],
        body,
    )
        .into_response())
}
