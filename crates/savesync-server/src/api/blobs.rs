use std::io::{self, Read};

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use savesync_core::api::{ErrorCode, MAX_MISSING_QUERY, MissingBlobsRequest, MissingBlobsResponse};
use savesync_core::{Sha256, Sha256Hasher};
use tokio::sync::mpsc;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::ReceiverStream;

use super::{ApiJson, parse_id};
use crate::auth::{DeviceOnly, Principal};
use crate::blobs::{BlobStore, BlobWriteError};
use crate::error::{ApiError, ApiResult};
use crate::repo;
use crate::state::{AppState, Counters};

const CHUNK: usize = 64 * 1024;

pub async fn missing(
    State(state): State<AppState>,
    DeviceOnly(_device): DeviceOnly,
    ApiJson(request): ApiJson<MissingBlobsRequest>,
) -> ApiResult<Json<MissingBlobsResponse>> {
    if request.blobs.len() > MAX_MISSING_QUERY {
        return Err(ApiError::new(
            ErrorCode::PayloadTooLarge,
            format!("au plus {MAX_MISSING_QUERY} empreintes par requête"),
        ));
    }
    let missing = state
        .db
        .call(move |conn| Ok(repo::missing_blobs(conn, &request.blobs)?))
        .await?;
    Ok(Json(MissingBlobsResponse { missing }))
}

pub async fn put_blob(
    State(state): State<AppState>,
    DeviceOnly(_device): DeviceOnly,
    Path(hash): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<StatusCode> {
    let hash: Sha256 = parse_id(&hash, "empreinte")?;
    let known = state.db.call(move |conn| Ok(repo::blob_size(conn, &hash)?)).await?;
    if known.is_some() && state.blobs.exists(&hash) {
        // Déjà là : on rafraîchit sa date d'usage (délai de grâce du ménage) sans relire le corps.
        state
            .db
            .call(move |conn| Ok(repo::missing_blobs(conn, &[hash])?))
            .await?;
        return Ok(StatusCode::OK);
    }
    let max = state.config.max_blob_bytes;
    let announced = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    if announced.is_some_and(|length| length > max) {
        return Err(ApiError::new(
            ErrorCode::PayloadTooLarge,
            format!("fichier trop gros (au plus {max} octets)"),
        ));
    }
    state.ensure_space(announced.unwrap_or(0))?;

    let (sender, mut receiver) = mpsc::channel::<Bytes>(16);
    let store = state.blobs.clone();
    let writer = tokio::task::spawn_blocking(move || -> Result<_, BlobWriteError> {
        let mut writer = store.begin(hash, max)?;
        while let Some(chunk) = receiver.blocking_recv() {
            writer.write_chunk(&chunk)?;
        }
        Ok(writer)
    });
    let mut stream = body.into_data_stream();
    let mut body_error = None;
    while let Some(frame) = stream.next().await {
        match frame {
            Ok(chunk) => {
                if sender.send(chunk).await.is_err() {
                    break; // l'écriture a échoué : son erreur est lue plus bas
                }
            }
            Err(e) => {
                body_error = Some(e);
                break;
            }
        }
    }
    drop(sender);
    let writer = writer.await.map_err(|e| ApiError::internal("écriture du blob", e))?;
    let writer = writer.map_err(|e| write_error(&hash, e))?;
    if let Some(e) = body_error {
        // Envoi interrompu : le fichier temporaire disparaît avec `writer`, rien n'est visible.
        tracing::info!("envoi de {hash} interrompu : {e}");
        return Err(ApiError::bad_request("envoi interrompu"));
    }
    let _gate = state.blob_gate.read().await;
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

pub(crate) fn write_error(hash: &Sha256, error: BlobWriteError) -> ApiError {
    match error {
        BlobWriteError::HashMismatch { actual, .. } => ApiError::new(
            ErrorCode::HashMismatch,
            format!("contenu reçu d'empreinte {actual}, différente de {hash}"),
        ),
        BlobWriteError::TooLarge(max) => ApiError::new(
            ErrorCode::PayloadTooLarge,
            format!("fichier trop gros (au plus {max} octets)"),
        ),
        BlobWriteError::Io(e) => ApiError::io("écriture du blob", &e),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeSpec {
    Full,
    Partial { start: u64, end: u64 },
    Unsatisfiable,
}

/// Une forme non prise en charge donne le contenu entier, comme le permet la RFC 9110.
pub fn parse_range(header: Option<&str>, size: u64) -> RangeSpec {
    let Some(spec) = header.and_then(|h| h.trim().strip_prefix("bytes=")) else {
        return RangeSpec::Full;
    };
    if spec.contains(',') {
        return RangeSpec::Full;
    }
    let Some((first, last)) = spec.trim().split_once('-') else {
        return RangeSpec::Full;
    };
    let parse = |text: &str| text.trim().parse::<u64>().ok();
    match (first.trim().is_empty(), last.trim().is_empty()) {
        (true, false) => match parse(last) {
            None => RangeSpec::Full,
            Some(0) => RangeSpec::Unsatisfiable,
            Some(_) if size == 0 => RangeSpec::Unsatisfiable,
            Some(suffix) => RangeSpec::Partial {
                start: size.saturating_sub(suffix),
                end: size - 1,
            },
        },
        (false, true) => match parse(first) {
            None => RangeSpec::Full,
            Some(start) if start >= size => RangeSpec::Unsatisfiable,
            Some(start) => RangeSpec::Partial { start, end: size - 1 },
        },
        (false, false) => match (parse(first), parse(last)) {
            (Some(start), Some(end)) if start <= end => {
                if start >= size {
                    RangeSpec::Unsatisfiable
                } else {
                    RangeSpec::Partial {
                        start,
                        end: end.min(size - 1),
                    }
                }
            }
            _ => RangeSpec::Full,
        },
        (true, true) => RangeSpec::Full,
    }
}

pub async fn get_blob(
    State(state): State<AppState>,
    _principal: Principal,
    Path(hash): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let hash: Sha256 = parse_id(&hash, "empreinte")?;
    let size = state
        .db
        .call(move |conn| Ok(repo::blob_size(conn, &hash)?))
        .await?
        .ok_or_else(|| ApiError::not_found("blob inconnu"))?;
    let range = parse_range(headers.get(header::RANGE).and_then(|v| v.to_str().ok()), size);
    let (status, start, length) = match range {
        RangeSpec::Full => (StatusCode::OK, 0, size),
        RangeSpec::Partial { start, end } => (StatusCode::PARTIAL_CONTENT, start, end - start + 1),
        RangeSpec::Unsatisfiable => {
            let mut response = ApiError::with_status(
                StatusCode::RANGE_NOT_SATISFIABLE,
                ErrorCode::BadRequest,
                "plage hors du fichier",
            )
            .into_response();
            if let Ok(value) = HeaderValue::from_str(&format!("bytes */{size}")) {
                response.headers_mut().insert(header::CONTENT_RANGE, value);
            }
            return Ok(response);
        }
    };
    let reader = {
        let store = state.blobs.clone();
        tokio::task::spawn_blocking(move || store.open_reader(&hash))
            .await
            .map_err(|e| ApiError::internal("lecture du blob", e))?
            .map_err(|e| ApiError::internal(&format!("blob {hash} illisible"), e))?
    };
    let verify = (status == StatusCode::OK).then_some(hash);
    let body = stream_reader(reader, start, length, verify);
    let mut response = Response::new(body);
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=31536000, immutable"),
    );
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    if let Ok(etag) = HeaderValue::from_str(&format!("\"{hash}\"")) {
        headers.insert(header::ETAG, etag);
    }
    if status == StatusCode::PARTIAL_CONTENT
        && let Ok(value) = HeaderValue::from_str(&format!("bytes {start}-{}/{size}", start + length - 1))
    {
        headers.insert(header::CONTENT_RANGE, value);
    }
    Ok(response)
}

/// Avec `verify`, le flux est coupé si l'empreinte diffère : le client ne reçoit jamais en silence un blob abîmé.
pub fn stream_reader(mut reader: impl Read + Send + 'static, skip: u64, length: u64, verify: Option<Sha256>) -> Body {
    let (sender, receiver) = mpsc::channel::<io::Result<Bytes>>(8);
    tokio::task::spawn_blocking(move || {
        let result = (|| -> io::Result<()> {
            if skip > 0 {
                let skipped = io::copy(&mut (&mut reader).take(skip), &mut io::sink())?;
                if skipped < skip {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "blob plus court que prévu",
                    ));
                }
            }
            let mut hasher = Sha256Hasher::new();
            let mut remaining = length;
            let mut buffer = vec![0u8; CHUNK];
            while remaining > 0 {
                let want = usize::try_from(remaining.min(CHUNK as u64)).unwrap_or(CHUNK);
                let read = reader.read(&mut buffer[..want])?;
                if read == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "blob plus court que prévu",
                    ));
                }
                if verify.is_some() {
                    hasher.update(&buffer[..read]);
                }
                remaining -= read as u64;
                if sender
                    .blocking_send(Ok(Bytes::copy_from_slice(&buffer[..read])))
                    .is_err()
                {
                    return Ok(()); // client parti
                }
            }
            if let Some(expected) = verify {
                let actual = hasher.finalize();
                if actual != expected {
                    tracing::error!("blob {expected} abîmé sur le disque (empreinte lue {actual})");
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "blob abîmé"));
                }
            }
            Ok(())
        })();
        if let Err(e) = result {
            let _ = sender.blocking_send(Err(e));
        }
    });
    Body::from_stream(ReceiverStream::new(receiver))
}

pub async fn read_blob(store: &BlobStore, hash: Sha256) -> ApiResult<Vec<u8>> {
    let store = store.clone();
    tokio::task::spawn_blocking(move || store.read_all(&hash))
        .await
        .map_err(|e| ApiError::internal("lecture du blob", e))?
        .map_err(|e| ApiError::internal(&format!("blob {hash} illisible"), e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        use RangeSpec::*;
        assert_eq!(parse_range(None, 10), Full);
        assert_eq!(parse_range(Some("bytes=0-3"), 10), Partial { start: 0, end: 3 });
        assert_eq!(parse_range(Some("bytes=5-"), 10), Partial { start: 5, end: 9 });
        assert_eq!(parse_range(Some("bytes=-4"), 10), Partial { start: 6, end: 9 });
        assert_eq!(parse_range(Some("bytes=-40"), 10), Partial { start: 0, end: 9 });
        assert_eq!(parse_range(Some("bytes=8-100"), 10), Partial { start: 8, end: 9 });
        assert_eq!(parse_range(Some("bytes=10-"), 10), Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=-0"), 10), Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=0-"), 0), Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=3-1"), 10), Full);
        assert_eq!(parse_range(Some("bytes=0-1,4-5"), 10), Full);
        assert_eq!(parse_range(Some("items=0-1"), 10), Full);
        assert_eq!(parse_range(Some("bytes=x-1"), 10), Full);
    }
}
