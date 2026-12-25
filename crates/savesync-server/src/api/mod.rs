use std::time::Instant;

use axum::Router;
use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, FromRequest, Request};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use savesync_core::GameKey;
use savesync_core::api::{ErrorCode, routes};
use serde::de::DeserializeOwned;

use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

pub mod admin;
pub mod blobs;
pub mod devices;
pub mod events;
pub mod games;
pub mod invitations;
pub mod manage;
pub mod pairing;
pub mod server;
pub mod snapshots;
pub mod uploads;
pub mod web;

pub const SNAPSHOT_BODY_LIMIT: usize = 64 * 1024 * 1024;
pub const JSON_BODY_LIMIT: usize = 2 * 1024 * 1024;

pub fn router(state: AppState) -> Router {
    Router::new()
        .route(routes::HEALTHZ, get(server::healthz))
        .route(routes::INFO, get(server::info))
        .route(routes::PAIR, post(pairing::create))
        .route(routes::PAIR_STATUS, get(pairing::status))
        .route(routes::PAIR_CONFIRM, post(pairing::confirm))
        .route(routes::INVITE, post(invitations::accept))
        .route(routes::PAIRING_REQUESTS, get(pairing::list))
        .route(routes::PAIRING_REQUEST_APPROVE, post(pairing::approve))
        .route(routes::PAIRING_REQUEST_REJECT, post(pairing::reject))
        .route(routes::DEVICES, get(devices::list))
        .route(routes::DEVICE, delete(devices::revoke))
        .route(routes::GAMES, get(games::list))
        .route(routes::GAME, get(games::get_one).patch(games::update))
        .route(routes::BLOBS_MISSING, post(blobs::missing))
        .route(
            routes::BLOB,
            put(blobs::put_blob)
                .get(blobs::get_blob)
                .layer(DefaultBodyLimit::disable()),
        )
        .route(
            routes::GAME_SNAPSHOTS,
            get(snapshots::list)
                .post(snapshots::create)
                .layer(DefaultBodyLimit::max(SNAPSHOT_BODY_LIMIT)),
        )
        .route(routes::GAME_SNAPSHOT, get(snapshots::get_one).patch(snapshots::update))
        .route(routes::GAME_SNAPSHOT_ZIP, get(snapshots::zip))
        .route(routes::GAME_SNAPSHOT_DIFF, get(snapshots::diff))
        .route(routes::UPLOADS, post(uploads::create))
        .route(
            routes::UPLOAD,
            get(uploads::status)
                .patch(uploads::append)
                .delete(uploads::abandon)
                .layer(DefaultBodyLimit::disable()),
        )
        .route(routes::UPLOAD_COMPLETE, post(uploads::complete))
        .route(routes::EVENTS, get(events::stream))
        .route(server::METRICS, get(server::metrics))
        .route(admin::LOGIN, post(admin::login))
        .route(admin::LOGOUT, post(admin::logout))
        .route(admin::STATUS, get(admin::status))
        .route(admin::SETTINGS, put(admin::update_settings))
        .route(admin::GC, post(admin::run_gc))
        .route(
            invitations::INVITATIONS,
            get(invitations::list).post(invitations::create),
        )
        .route(invitations::INVITATION, delete(invitations::revoke))
        .route(manage::TRASH, get(manage::trash_list))
        .route(manage::TRASH_GAME, delete(manage::purge_game))
        .route(manage::TRASH_GAME_RESTORE, post(manage::restore_game))
        .route(manage::TRASH_SNAPSHOT, delete(manage::purge_snapshot))
        .route(manage::TRASH_SNAPSHOT_RESTORE, post(manage::restore_snapshot))
        .route(manage::GAME, delete(manage::delete_game))
        .route(manage::GAME_SNAPSHOT, delete(manage::delete_snapshot))
        .route(manage::GAME_MERGE, post(manage::merge_game))
        .route(manage::GAME_LOCATIONS, get(manage::game_locations))
        .route(manage::AUDIT, get(manage::audit_list))
        .route(
            manage::NOTIFICATIONS,
            get(manage::notifications).put(manage::update_notifications),
        )
        .route(manage::NOTIFICATIONS_TEST, post(manage::test_notifications))
        .route(
            manage::INTEGRITY,
            get(manage::integrity_status).post(manage::integrity_run),
        )
        .route(manage::EXPORT_READABLE, get(manage::export_readable))
        .route(manage::EXPORT_ARCHIVE, get(manage::export_archive))
        .merge(web::routes())
        .fallback(not_found)
        .layer(DefaultBodyLimit::max(JSON_BODY_LIMIT))
        .layer(middleware::from_fn(log_requests))
        .with_state(state)
}

async fn not_found() -> ApiError {
    ApiError::not_found("route inconnue")
}

async fn log_requests(request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let started = Instant::now();
    let response = next.run(request).await;
    let status = response.status();
    let elapsed = started.elapsed().as_millis();
    if status.is_server_error() {
        tracing::warn!("{method} {path} → {status} ({elapsed} ms)");
    } else if status.is_client_error() || method != axum::http::Method::GET {
        tracing::info!("{method} {path} → {status} ({elapsed} ms)");
    } else {
        tracing::debug!("{method} {path} → {status} ({elapsed} ms)");
    }
    response
}

pub struct ApiJson<T>(pub T);

impl<S, T> FromRequest<S> for ApiJson<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        match axum::Json::<T>::from_request(request, state).await {
            Ok(axum::Json(value)) => Ok(Self(value)),
            Err(rejection) => Err(json_rejection(rejection)),
        }
    }
}

fn json_rejection(rejection: JsonRejection) -> ApiError {
    if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
        return ApiError::new(ErrorCode::PayloadTooLarge, "corps trop gros");
    }
    ApiError::bad_request(rejection.body_text())
}

pub fn parse_game_key(text: &str) -> ApiResult<GameKey> {
    text.parse()
        .map_err(|e: savesync_core::GameKeyError| ApiError::new(ErrorCode::InvalidGameKey, e.to_string()))
}

pub fn parse_id<T: std::str::FromStr>(text: &str, what: &str) -> ApiResult<T> {
    text.parse()
        .map_err(|_| ApiError::bad_request(format!("{what} illisible")))
}

pub fn json_response<T: serde::Serialize>(status: StatusCode, value: &T) -> Response {
    (status, axum::Json(value)).into_response()
}
