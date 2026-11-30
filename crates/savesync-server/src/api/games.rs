use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use savesync_core::Sha256;
use savesync_core::api::{GameList, GameSummary, ServerEvent, UpdateGameRequest};

use super::{ApiJson, parse_game_key};
use crate::audit;
use crate::auth::Principal;
use crate::error::{ApiError, ApiResult};
use crate::repo;
use crate::state::AppState;

pub async fn list(State(state): State<AppState>, principal: Principal, headers: HeaderMap) -> ApiResult<Response> {
    let games = state
        .db
        .call(move |conn| Ok(repo::list_games(conn, principal.user_id())?))
        .await?;
    let body = serde_json::to_vec(&GameList { games }).map_err(|e| ApiError::internal("liste des jeux", e))?;
    let etag = format!("\"{}\"", &Sha256::digest(&body).to_hex()[..32]);
    let matches = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(',')
                .any(|candidate| candidate.trim() == etag || candidate.trim() == "*")
        });
    let etag_value = HeaderValue::from_str(&etag).map_err(|e| ApiError::internal("ETag", e))?;
    if matches {
        return Ok((StatusCode::NOT_MODIFIED, [(header::ETAG, etag_value)]).into_response());
    }
    Ok((
        [
            (header::ETAG, etag_value),
            (header::CONTENT_TYPE, HeaderValue::from_static("application/json")),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-cache")),
        ],
        body,
    )
        .into_response())
}

pub async fn get_one(
    State(state): State<AppState>,
    principal: Principal,
    Path(key): Path<String>,
) -> ApiResult<Json<GameSummary>> {
    let key = parse_game_key(&key)?;
    let summary = state
        .db
        .call(move |conn| {
            let game = repo::require_game(conn, principal.user_id(), &key)?;
            Ok(repo::game_summary(conn, &game)?)
        })
        .await?;
    Ok(Json(summary))
}

pub async fn update(
    State(state): State<AppState>,
    principal: Principal,
    Path(key): Path<String>,
    ApiJson(update): ApiJson<UpdateGameRequest>,
) -> ApiResult<Json<GameSummary>> {
    let key = parse_game_key(&key)?;
    let renamed = update.name.is_some() || update.aliases.is_some();
    let (before, summary) = state
        .db
        .call(move |conn| {
            let game = repo::require_game(conn, principal.user_id(), &key)?;
            let keep_last = update.keep_last;
            let summary = repo::update_game(conn, &game, principal, update)?;
            let actor = principal.into();
            if summary.name != game.name {
                let detail = format!("« {} » devient « {} »", game.name, summary.name);
                audit::record(conn, actor, "game_renamed", Some(&game.key.to_string()), Some(&detail))?;
            }
            if let Some(keep_last) = keep_last.filter(|n| Some(*n) != game.keep_last) {
                let detail = format!("{keep_last} dernières versions gardées");
                audit::record(conn, actor, "game_retention", Some(&summary.name), Some(&detail))?;
            }
            Ok((game, summary))
        })
        .await?;
    if before.needs_review != summary.needs_review {
        state.events.publish(ServerEvent::NeedsReview {
            game: summary.key.clone(),
            needs_review: summary.needs_review,
        });
    }
    if renamed {
        state.events.publish(ServerEvent::GamesChanged);
    }
    Ok(Json(summary))
}
