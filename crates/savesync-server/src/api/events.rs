use std::convert::Infallible;
use std::time::Duration;

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use savesync_core::api::{EVENTS_KEEP_ALIVE_MS, ErrorCode, ServerEvent};
use tokio::sync::{broadcast, mpsc};
use tokio::time::{Instant, interval_at};
use tokio_stream::wrappers::ReceiverStream;

use crate::auth::{Credential, Principal};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

const MAX_CLIENTS: u64 = 64;
/// Une session expirée ou une clé changée en ligne de commande ne passe pas par ce processus.
const RECHECK: Duration = Duration::from_secs(300);

fn to_sse(event: &ServerEvent) -> Event {
    let data = serde_json::to_string(event).unwrap_or_else(|_| "{}".into());
    Event::default().event(event.name()).data(data)
}

async fn still_valid(state: &AppState, credential: &Credential) -> bool {
    let credential = credential.clone();
    state
        .db
        .call(move |conn| Ok(credential.still_valid(conn)?))
        .await
        .unwrap_or(false)
}

pub async fn stream(
    State(state): State<AppState>,
    principal: Principal,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let Some(client) = state.events.try_connect(MAX_CLIENTS) else {
        return Err(ApiError::new(
            ErrorCode::RateLimited,
            "trop de connexions au flux d'événements",
        ));
    };
    let credential = Credential::of(&headers, principal);
    let (mut events, mut closed) = state.events.subscribe();
    let mut access = state.events.access_changes();
    let (sender, receiver) = mpsc::channel::<Result<Event, Infallible>>(16);
    tokio::spawn(async move {
        let _client = client;
        if *closed.borrow_and_update() {
            return;
        }
        let mut recheck = interval_at(Instant::now() + RECHECK, RECHECK);
        loop {
            let event = tokio::select! {
                _ = closed.changed() => break,
                _ = sender.closed() => break,
                changed = access.changed() => {
                    if changed.is_err() || !still_valid(&state, &credential).await {
                        break;
                    }
                    continue;
                }
                _ = recheck.tick() => {
                    if !still_valid(&state, &credential).await {
                        break;
                    }
                    continue;
                }
                received = events.recv() => match received {
                    Ok(event) => event,
                    Err(broadcast::error::RecvError::Lagged(_)) => ServerEvent::Resync,
                    Err(broadcast::error::RecvError::Closed) => break,
                },
            };
            if sender.send(Ok(to_sse(&event))).await.is_err() {
                break;
            }
        }
    });
    let interval = Duration::from_millis(EVENTS_KEEP_ALIVE_MS.unsigned_abs());
    Ok(Sse::new(ReceiverStream::new(receiver)).keep_alive(KeepAlive::new().interval(interval)))
}
