use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use savesync_core::api::{ErrorCode, GameList, GameSummary, ServerEvent, UpdateGameRequest};
use savesync_core::{SavePattern, Sha256};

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
    ApiJson(mut body): ApiJson<serde_json::Value>,
) -> ApiResult<Json<GameSummary>> {
    let key = parse_game_key(&key)?;
    let remove = take_patterns(&mut body)?;
    let update: UpdateGameRequest =
        serde_json::from_value(body).map_err(|e| ApiError::bad_request(format!("requête illisible : {e}")))?;
    let renamed = update.name.is_some() || update.aliases.is_some();
    let (before, summary, changes) = state
        .db
        .call(move |conn| {
            let game = repo::require_game(conn, principal.user_id(), &key)?;
            let keep_last = update.keep_last;
            let (summary, changes) = repo::update_game(conn, &game, principal, update, &remove)?;
            let actor = principal.into();
            if changes.any() {
                let detail = format!(
                    "{} emplacement(s) ajouté(s) ou confirmé(s), {} retiré(s)",
                    changes.added, changes.removed
                );
                audit::record(conn, actor, "game_locations", Some(&summary.name), Some(&detail))?;
            }
            if summary.name != game.name {
                let detail = format!("« {} » devient « {} »", game.name, summary.name);
                audit::record(conn, actor, "game_renamed", Some(&game.key.to_string()), Some(&detail))?;
            }
            if let Some(keep_last) = keep_last.filter(|n| Some(*n) != game.keep_last) {
                let detail = format!("{keep_last} dernières versions gardées");
                audit::record(conn, actor, "game_retention", Some(&summary.name), Some(&detail))?;
            }
            Ok((game, summary, changes))
        })
        .await?;
    if before.needs_review != summary.needs_review {
        state.events.publish(ServerEvent::NeedsReview {
            game: summary.key.clone(),
            needs_review: summary.needs_review,
        });
    }
    if renamed || changes.any() {
        state.events.publish(ServerEvent::GamesChanged);
    }
    Ok(Json(summary))
}

/// Un motif à ajouter illisible ou trop large est une erreur de contenu (422). Les retraits sont sortis tels quels :
/// un motif que ce serveur ne sait plus lire doit rester retirable.
fn take_patterns(body: &mut serde_json::Value) -> ApiResult<Vec<String>> {
    let added = body
        .get("add_save_locations")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|location| location.get("pattern")?.as_str());
    for text in added {
        SavePattern::parse(text)
            .map_err(|e| ApiError::new(ErrorCode::InvalidPath, format!("emplacement « {text} » : {e}")))?;
    }
    let Some(removed) = body.as_object_mut().and_then(|o| o.remove("remove_save_locations")) else {
        return Ok(Vec::new());
    };
    if removed.is_null() {
        return Ok(Vec::new());
    }
    serde_json::from_value(removed)
        .map_err(|e| ApiError::bad_request(format!("remove_save_locations : liste de chaînes attendue ({e})")))
}
