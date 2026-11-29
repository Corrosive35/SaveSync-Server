use std::io::{self, Read, Write};

use axum::Json;
use axum::body::{Body, Bytes as BodyBytes};
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use bytes::Bytes;
use savesync_core::api::{
    CreateSnapshotRequest, ErrorCode, ListSnapshotsQuery, MAX_SNAPSHOTS_PAGE, SnapshotDetail, SnapshotList,
    SnapshotSummary, UpdateSnapshotRequest,
};
use savesync_core::ids::SnapshotId;
use savesync_core::snapshot::SnapshotManifest;
use savesync_core::time::UnixMillis;
use savesync_core::{LogicalPath, Sha256, Sha256Hasher};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use zip::write::SimpleFileOptions;

use super::blobs::read_blob;
use super::{ApiJson, json_response, parse_game_key, parse_id};
use crate::auth::{DeviceOnly, Principal};
use crate::blobs::BlobStore;
use crate::error::{ApiError, ApiResult};
use crate::repo::{self, GameRow};
use crate::state::AppState;

pub async fn list(
    State(state): State<AppState>,
    principal: Principal,
    Path(key): Path<String>,
    query: Result<Query<ListSnapshotsQuery>, QueryRejection>,
) -> ApiResult<Json<SnapshotList>> {
    let key = parse_game_key(&key)?;
    let Query(query) = query.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let limit = query.limit.unwrap_or(MAX_SNAPSHOTS_PAGE);
    if limit == 0 || limit > MAX_SNAPSHOTS_PAGE {
        return Err(ApiError::bad_request(format!(
            "limit : entre 1 et {MAX_SNAPSHOTS_PAGE}"
        )));
    }
    let snapshots = state
        .db
        .call(move |conn| {
            let game = repo::require_game(conn, principal.user_id(), &key)?;
            Ok(repo::list_snapshots(conn, &game, limit, query.before_seq)?)
        })
        .await?;
    Ok(Json(SnapshotList { snapshots }))
}

pub fn parse_create_request(body: &[u8]) -> ApiResult<CreateSnapshotRequest> {
    let error = match serde_json::from_slice::<CreateSnapshotRequest>(body) {
        Ok(request) => return Ok(request),
        Err(error) => error,
    };
    if error.is_data()
        && let Ok(value) = serde_json::from_slice::<serde_json::Value>(body)
        && let Some(entries) = value.get("entries").and_then(serde_json::Value::as_array)
    {
        for path in entries.iter().filter_map(|entry| entry.get("path")?.as_str()) {
            if let Err(e) = LogicalPath::parse(path) {
                return Err(ApiError::new(ErrorCode::InvalidPath, format!("{path:?} : {e}")));
            }
        }
    }
    Err(ApiError::bad_request(format!("corps illisible : {error}")))
}

pub async fn create(
    State(state): State<AppState>,
    DeviceOnly(device): DeviceOnly,
    Path(key): Path<String>,
    body: BodyBytes,
) -> ApiResult<Response> {
    let key = parse_game_key(&key)?;
    let request = parse_create_request(&body)?;
    drop(body);
    repo::validate_commit(&request)?;
    state.ensure_space(64 * 1024)?;
    // Le ménage ne doit pas supprimer un blob entre la vérification « tous présents » et la fin du commit.
    let _gate = state.blob_gate.read().await;
    let blobs = state.blobs.clone();
    let response = state
        .db
        .call(move |conn| repo::commit_snapshot(conn, &blobs, device.user_id, device.id, &key, request))
        .await?;
    Ok(json_response(StatusCode::CREATED, &response))
}

async fn find_snapshot(
    state: &AppState,
    principal: Principal,
    key: &str,
    snapshot_id: &str,
) -> ApiResult<(GameRow, SnapshotSummary)> {
    let key = parse_game_key(key)?;
    let id: SnapshotId = parse_id(snapshot_id, "identifiant de version")?;
    state
        .db
        .call(move |conn| {
            let game = repo::require_game(conn, principal.user_id(), &key)?;
            let summary =
                repo::snapshot_summary(conn, &game, &id)?.ok_or_else(|| ApiError::not_found("version inconnue"))?;
            Ok((game, summary))
        })
        .await
}

async fn load_manifest(state: &AppState, hash: Sha256) -> ApiResult<(SnapshotManifest, Vec<u8>)> {
    let bytes = read_blob(&state.blobs, hash).await?;
    let manifest = SnapshotManifest::from_canonical_json(&bytes)
        .map_err(|e| ApiError::internal(&format!("manifeste {hash} illisible"), e))?;
    Ok((manifest, bytes))
}

pub async fn get_one(
    State(state): State<AppState>,
    principal: Principal,
    Path((key, snapshot_id)): Path<(String, String)>,
) -> ApiResult<Json<SnapshotDetail>> {
    let (_, snapshot) = find_snapshot(&state, principal, &key, &snapshot_id).await?;
    let (manifest, _) = load_manifest(&state, snapshot.manifest_sha256).await?;
    Ok(Json(SnapshotDetail { snapshot, manifest }))
}

pub async fn update(
    State(state): State<AppState>,
    principal: Principal,
    Path((key, snapshot_id)): Path<(String, String)>,
    ApiJson(update): ApiJson<UpdateSnapshotRequest>,
) -> ApiResult<Json<SnapshotSummary>> {
    let key = parse_game_key(&key)?;
    let id: SnapshotId = parse_id(&snapshot_id, "identifiant de version")?;
    let summary = state
        .db
        .call(move |conn| {
            let game = repo::require_game(conn, principal.user_id(), &key)?;
            repo::update_snapshot(conn, &game, &id, &update)
        })
        .await?;
    Ok(Json(summary))
}

pub async fn zip(
    State(state): State<AppState>,
    principal: Principal,
    Path((key, snapshot_id)): Path<(String, String)>,
) -> ApiResult<Response> {
    let (game, snapshot) = find_snapshot(&state, principal, &key, &snapshot_id).await?;
    let (manifest, manifest_bytes) = load_manifest(&state, snapshot.manifest_sha256).await?;
    let (sender, receiver) = mpsc::channel::<io::Result<Bytes>>(8);
    let store = state.blobs.clone();
    tokio::task::spawn_blocking(move || {
        let writer = ChannelWriter {
            sender: sender.clone(),
            buffer: Vec::with_capacity(CHUNK),
        };
        if let Err(e) = write_zip(&store, &manifest, &manifest_bytes, writer) {
            tracing::warn!("archive ZIP interrompue : {e}");
            let _ = sender.blocking_send(Err(e));
        }
    });
    let file_name = format!("{}-v{}.zip", ascii_file_name(&game.key.to_string()), snapshot.seq);
    let mut response = Response::new(Body::from_stream(ReceiverStream::new(receiver)));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/zip"));
    if let Ok(value) = HeaderValue::from_str(&format!("attachment; filename=\"{file_name}\"")) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    Ok(response)
}

const CHUNK: usize = 64 * 1024;

fn ascii_file_name(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// Jeton sans chevrons en premier dossier : lisible sous Windows.
pub fn zip_path(path: &LogicalPath) -> String {
    format!("{}/{}", path.root().name(), path.rel())
}

fn write_zip(
    store: &BlobStore,
    manifest: &SnapshotManifest,
    manifest_bytes: &[u8],
    writer: ChannelWriter,
) -> io::Result<()> {
    let mut zip = zip::ZipWriter::new_stream(writer);
    let deflated = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for entry in &manifest.entries {
        let options = deflated
            .large_file(entry.size >= u64::from(u32::MAX))
            .last_modified_time(zip_time(entry.mtime_ms));
        zip.start_file(zip_path(&entry.path), options)
            .map_err(io::Error::other)?;
        let mut reader = HashingReader {
            inner: store.open_reader(&entry.sha256)?,
            hasher: Sha256Hasher::new(),
        };
        io::copy(&mut reader, &mut zip)?;
        if reader.hasher.finalize() != entry.sha256 {
            tracing::error!("blob {} abîmé sur le disque", entry.sha256);
            return Err(io::Error::new(io::ErrorKind::InvalidData, "blob abîmé"));
        }
    }
    zip.start_file(
        "manifest.json",
        deflated.last_modified_time(zip_time(manifest.created_at_ms)),
    )
    .map_err(io::Error::other)?;
    zip.write_all(manifest_bytes)?;
    let mut writer = zip.finish().map_err(io::Error::other)?.into_inner();
    writer.flush()
}

/// Avant 1980 ou illisible : 1980-01-01, minimum du format ZIP.
fn zip_time(time: UnixMillis) -> zip::DateTime {
    let seconds = time.0.div_euclid(1000);
    let days = seconds.div_euclid(86_400);
    let in_day = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let converted = u16::try_from(year).ok().and_then(|year| {
        zip::DateTime::from_date_and_time(
            year,
            month,
            day,
            (in_day / 3600) as u8,
            ((in_day % 3600) / 60) as u8,
            (in_day % 60) as u8,
        )
        .ok()
    });
    converted.unwrap_or_default()
}

/// Algorithme de H. Hinnant : jours depuis 1970-01-01 → (année, mois, jour).
pub(crate) fn civil_from_days(days: i64) -> (i64, u8, u8) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

struct HashingReader<R> {
    inner: R,
    hasher: Sha256Hasher,
}

impl<R: Read> Read for HashingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buf)?;
        self.hasher.update(&buf[..read]);
        Ok(read)
    }
}

struct ChannelWriter {
    sender: mpsc::Sender<io::Result<Bytes>>,
    buffer: Vec<u8>,
}

impl ChannelWriter {
    fn send_buffer(&mut self) -> io::Result<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let chunk = Bytes::from(std::mem::replace(&mut self.buffer, Vec::with_capacity(CHUNK)));
        self.sender
            .blocking_send(Ok(chunk))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "client parti"))
    }
}

impl Write for ChannelWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buffer.extend_from_slice(data);
        if self.buffer.len() >= CHUNK {
            self.send_buffer()?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.send_buffer()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        let time = zip_time(UnixMillis(1_764_424_800_000));
        assert_eq!((time.year(), time.month(), time.day(), time.hour()), (2025, 11, 29, 14));
        assert_eq!(zip_time(UnixMillis(0)), zip::DateTime::default());
    }

    #[test]
    fn names() {
        let path = LogicalPath::parse("<winAppData>/Celeste/0.celeste").unwrap();
        assert_eq!(zip_path(&path), "winAppData/Celeste/0.celeste");
        assert_eq!(ascii_file_name("nonsteam:ведьмак-3"), "nonsteam---------3");
        assert_eq!(ascii_file_name("steam:620"), "steam-620");
    }

    #[test]
    fn bad_paths_are_reported() {
        let body = br#"{"parent":null,"reason":"auto","captured_at_ms":1,"entries":[
            {"path":"<home>/../x","sha256":"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
             "size":0,"mtime_ms":0}]}"#;
        let error = parse_create_request(body).unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidPath);
        assert_eq!(parse_create_request(b"{").unwrap_err().code(), ErrorCode::BadRequest);
        assert_eq!(parse_create_request(b"{}").unwrap_err().code(), ErrorCode::BadRequest);
    }
}
