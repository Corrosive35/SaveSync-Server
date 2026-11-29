use axum::Json;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use savesync_core::api::ServerInfo;

use crate::state::AppState;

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
