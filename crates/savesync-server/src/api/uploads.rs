use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use savesync_core::api::{CreateUploadRequest, ErrorCode, UPLOAD_OFFSET_HEADER, UploadSession};
use savesync_core::{UnixMillis, UploadId};
use tokio::sync::mpsc;
use tokio_stream::StreamExt;

use super::blobs::write_error;
use super::{ApiJson, json_response, parse_id};
use crate::auth::DeviceOnly;
use crate::blobs::BlobWriteError;
use crate::error::{ApiError, ApiResult};
use crate::repo;
use crate::state::{AppState, Counters};
use crate::uploads::{Opened, Upload};

/// Coupe un morceau qui n'avance plus : sinon une connexion perdue garderait la session.
pub const BODY_IDLE: Duration = Duration::from_secs(30);
const LOCK_WAIT: Duration = Duration::from_secs(45);

fn unknown() -> ApiError {
    ApiError::not_found("session d'envoi inconnue ou expirée")
}

fn busy() -> ApiError {
    ApiError::new(ErrorCode::RateLimited, "un autre envoi est en cours pour cette session")
}

fn find(state: &AppState, id: &str, device: &DeviceOnly) -> ApiResult<Arc<Upload>> {
    let id: UploadId = parse_id(id, "session d'envoi")?;
    state.uploads.find(&id, device.0.id).ok_or_else(unknown)
}

async fn already_stored(state: &AppState, upload_hash: savesync_core::Sha256) -> ApiResult<bool> {
    let known = state
        .db
        .call(move |conn| Ok(repo::blob_size(conn, &upload_hash)?))
        .await?;
    if known.is_none() || !state.blobs.exists(&upload_hash) {
        return Ok(false);
    }
    state
        .db
        .call(move |conn| Ok(repo::missing_blobs(conn, &[upload_hash])?))
        .await?;
    Ok(true)
}

pub async fn create(
    State(state): State<AppState>,
    device: DeviceOnly,
    ApiJson(request): ApiJson<CreateUploadRequest>,
) -> ApiResult<Response> {
    if !state.config.resumable_uploads {
        return Err(ApiError::not_found("route inconnue"));
    }
    let CreateUploadRequest { sha256, size } = request;
    let max = state.config.max_blob_bytes;
    if size > max {
        return Err(ApiError::new(
            ErrorCode::PayloadTooLarge,
            format!("fichier trop gros (au plus {max} octets)"),
        ));
    }
    if already_stored(&state, sha256).await? {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    state.ensure_space(size)?;
    let store = state.blobs.clone();
    let writer = tokio::task::spawn_blocking(move || store.begin(sha256, size))
        .await
        .map_err(|e| ApiError::internal("session d'envoi", e))?
        .map_err(|e| ApiError::io("session d'envoi", &e))?;
    let upload = Upload::new(device.0.id, sha256, size, writer, UnixMillis::now());
    let (opened, dropped) = state.uploads.open(upload);
    tokio::task::spawn_blocking(move || drop(dropped));
    match opened {
        Ok(Opened::Created(upload)) => {
            Counters::add(&state.counters.uploads_opened, 1);
            Ok(json_response(StatusCode::CREATED, &upload.session()))
        }
        Ok(Opened::Existing(upload)) => {
            upload.touch(UnixMillis::now());
            Ok(json_response(StatusCode::OK, &upload.session()))
        }
        Err(_) => Err(ApiError::new(
            ErrorCode::RateLimited,
            "trop d'envois en cours sur le serveur, nouvel essai plus tard",
        )),
    }
}

pub async fn status(
    State(state): State<AppState>,
    device: DeviceOnly,
    Path(id): Path<String>,
) -> ApiResult<Json<UploadSession>> {
    let upload = find(&state, &id, &device)?;
    upload.touch(UnixMillis::now());
    Ok(Json(upload.session()))
}

pub async fn abandon(
    State(state): State<AppState>,
    device: DeviceOnly,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let upload = find(&state, &id, &device)?;
    let removed = state.uploads.remove(&upload.id);
    drop(upload);
    tokio::task::spawn_blocking(move || drop(removed));
    Ok(StatusCode::NO_CONTENT)
}

pub async fn append(
    State(state): State<AppState>,
    device: DeviceOnly,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Json<UploadSession>> {
    let upload = find(&state, &id, &device)?;
    let offset = headers
        .get(UPLOAD_OFFSET_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .ok_or_else(|| ApiError::bad_request("en-tête Upload-Offset absent ou illisible"))?;
    let announced = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    // Une connexion coupée abandonne le traitement de la requête : l'écriture doit aller au bout quand même.
    tokio::spawn(append_chunk(state, upload, offset, announced, body))
        .await
        .map_err(|e| ApiError::internal("envoi d'un morceau", e))?
}

async fn append_chunk(
    state: AppState,
    upload: Arc<Upload>,
    offset: u64,
    announced: Option<u64>,
    body: Body,
) -> ApiResult<Json<UploadSession>> {
    let mut slot = tokio::time::timeout(LOCK_WAIT, upload.writer().lock())
        .await
        .map_err(|_| busy())?;
    let current = upload.offset();
    if offset != current {
        return Err(ApiError::offset_mismatch(current));
    }
    let remaining = upload.size - current;
    if announced.is_some_and(|length| length > remaining) {
        return Err(ApiError::new(
            ErrorCode::PayloadTooLarge,
            format!("au plus {remaining} octets restent à envoyer"),
        ));
    }
    state.ensure_space(announced.unwrap_or(0))?;
    let mut writer = slot.take().ok_or_else(unknown)?;

    let (sender, mut receiver) = mpsc::channel::<Bytes>(16);
    let size = upload.size;
    let task = tokio::task::spawn_blocking(move || {
        let mut result = Ok(());
        while let Some(chunk) = receiver.blocking_recv() {
            if writer.size() + chunk.len() as u64 > size {
                result = Err(BlobWriteError::TooLarge(size));
                break;
            }
            if let Err(e) = writer.write_chunk(&chunk) {
                result = Err(e);
                break;
            }
        }
        (writer, result)
    });
    let mut stream = body.into_data_stream();
    let mut cut = None;
    loop {
        match tokio::time::timeout(BODY_IDLE, stream.next()).await {
            Ok(Some(Ok(chunk))) => {
                if sender.send(chunk).await.is_err() {
                    break; // l'écriture a échoué : son erreur est lue plus bas
                }
            }
            Ok(Some(Err(e))) => {
                cut = Some(e.to_string());
                break;
            }
            Ok(None) => break,
            Err(_) => {
                cut = Some(format!("aucune donnée depuis {} s", BODY_IDLE.as_secs()));
                break;
            }
        }
    }
    drop(sender);
    let (writer, result) = match task.await {
        Ok(done) => done,
        Err(e) => {
            // L'écrivain est parti avec la tâche : gardée, la session serait rendue sans lui à chaque reprise.
            drop(slot);
            state.uploads.remove(&upload.id);
            return Err(ApiError::internal("envoi d'un morceau", e));
        }
    };
    upload.set_offset(writer.size());
    upload.touch(UnixMillis::now());
    match result {
        Ok(()) => *slot = Some(writer),
        Err(e @ BlobWriteError::TooLarge(_)) => {
            *slot = Some(writer);
            return Err(write_error(&upload.sha256, e));
        }
        Err(e) => {
            drop(slot);
            let removed = state.uploads.remove(&upload.id);
            tokio::task::spawn_blocking(move || {
                drop(writer);
                drop(removed);
            });
            return Err(write_error(&upload.sha256, e));
        }
    }
    if let Some(reason) = cut {
        // Ce qui est arrivé est gardé : le client relit la position et reprend.
        tracing::info!(
            "envoi de {} coupé à l'octet {} : {reason}",
            upload.sha256,
            upload.offset()
        );
        return Err(ApiError::bad_request("envoi interrompu"));
    }
    Ok(Json(upload.session()))
}

pub async fn complete(
    State(state): State<AppState>,
    device: DeviceOnly,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let upload = find(&state, &id, &device)?;
    tokio::spawn(finish(state, upload))
        .await
        .map_err(|e| ApiError::internal("fin de l'envoi", e))?
}

async fn finish(state: AppState, upload: Arc<Upload>) -> ApiResult<StatusCode> {
    let mut slot = tokio::time::timeout(LOCK_WAIT, upload.writer().lock())
        .await
        .map_err(|_| busy())?;
    let current = upload.offset();
    if current != upload.size {
        return Err(ApiError::offset_mismatch(current));
    }
    let writer = slot.take().ok_or_else(unknown)?;
    drop(slot);
    state.uploads.remove(&upload.id);
    let hash = upload.sha256;
    if let Err(e) = writer.check_hash() {
        tokio::task::spawn_blocking(move || drop(writer));
        return Err(write_error(&hash, e));
    }
    let _finishing = state.uploads.finishing.lock().await;
    let _gate = state.blob_gate.read().await;
    if already_stored(&state, hash).await? {
        tokio::task::spawn_blocking(move || drop(writer));
        return Ok(StatusCode::OK);
    }
    let stored = tokio::task::spawn_blocking(move || writer.finish())
        .await
        .map_err(|e| ApiError::internal("écriture du blob", e))?
        .map_err(|e| write_error(&hash, e))?;
    state
        .db
        .call(move |conn| Ok(repo::insert_blob(conn, &hash, stored)?))
        .await?;
    Counters::add(&state.counters.blobs_received, 1);
    Counters::add(&state.counters.bytes_received, stored.size);
    Ok(StatusCode::CREATED)
}
