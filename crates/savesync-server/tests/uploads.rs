mod common;

use std::time::Duration;

use bytes::Bytes;
use common::{TestServer, entry};
use reqwest::{Method, Response, StatusCode};
use savesync_core::api::{
    CreateUploadRequest, ErrorBody, ErrorCode, MissingBlobsRequest, MissingBlobsResponse, ServerFeature, ServerInfo,
    UPLOAD_OFFSET_HEADER, UploadSession,
};
use savesync_core::snapshot::SnapshotReason;
use savesync_core::{Sha256, UnixMillis};
use savesync_server::{maintenance, uploads};

fn content(size: usize) -> Vec<u8> {
    (0..size).map(|i| (i * 7 % 251) as u8).collect()
}

async fn create(server: &TestServer, token: &str, data: &[u8]) -> Response {
    server
        .device(token, Method::POST, "/api/v1/uploads")
        .json(&CreateUploadRequest {
            sha256: Sha256::digest(data),
            size: data.len() as u64,
        })
        .send()
        .await
        .unwrap()
}

async fn open(server: &TestServer, token: &str, data: &[u8]) -> UploadSession {
    let response = create(server, token, data).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    response.json().await.unwrap()
}

async fn patch(server: &TestServer, token: &str, session: &UploadSession, offset: u64, bytes: &[u8]) -> Response {
    server
        .device(token, Method::PATCH, &format!("/api/v1/uploads/{}", session.id))
        .header(UPLOAD_OFFSET_HEADER, offset)
        .body(bytes.to_vec())
        .send()
        .await
        .unwrap()
}

async fn position(server: &TestServer, token: &str, session: &UploadSession) -> Response {
    server
        .device(token, Method::GET, &format!("/api/v1/uploads/{}", session.id))
        .send()
        .await
        .unwrap()
}

async fn finish(server: &TestServer, token: &str, session: &UploadSession) -> Response {
    server
        .device(token, Method::POST, &format!("/api/v1/uploads/{}/complete", session.id))
        .send()
        .await
        .unwrap()
}

async fn missing(server: &TestServer, token: &str, hash: Sha256) -> bool {
    let response: MissingBlobsResponse = server
        .device(token, Method::POST, "/api/v1/blobs/missing")
        .json(&MissingBlobsRequest { blobs: vec![hash] })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    response.missing == [hash]
}

async fn read_blob(server: &TestServer, token: &str, hash: Sha256) -> Vec<u8> {
    let response = server
        .device(token, Method::GET, &format!("/api/v1/blobs/{hash}"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response.bytes().await.unwrap().to_vec()
}

async fn error(response: Response) -> ErrorBody {
    response.json().await.unwrap()
}

async fn wait_for_tmp(server: &TestServer, expected: usize) {
    for _ in 0..100 {
        if server.tmp_files() == expected {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(server.tmp_files(), expected, "fichiers partiels dans tmp/");
}

async fn wait_for_no_tmp(server: &TestServer) {
    wait_for_tmp(server, 0).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn chunks_then_verified_blob_then_snapshot() {
    let server = TestServer::start().await;
    let info: ServerInfo = server
        .client
        .get(server.url("/api/v1/info"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(info.supports(ServerFeature::ResumableUploads));
    let token = server.pair("PC").await;
    let data = content(1_000_000);
    let hash = Sha256::digest(&data);

    let session = open(&server, &token, &data).await;
    assert_eq!((session.offset, session.size, session.sha256), (0, 1_000_000, hash));
    assert!(session.expires_at_ms.0 > UnixMillis::now().0);
    let again = create(&server, &token, &data).await;
    assert_eq!(again.status(), StatusCode::OK, "la même session est reprise");
    assert_eq!(again.json::<UploadSession>().await.unwrap().id, session.id);

    let mut offset = 0;
    for chunk in data.chunks(300_000) {
        let response = patch(&server, &token, &session, offset, chunk).await;
        assert_eq!(response.status(), StatusCode::OK);
        let now: UploadSession = response.json().await.unwrap();
        offset += chunk.len() as u64;
        assert_eq!(now.offset, offset);
    }
    assert!(missing(&server, &token, hash).await, "rien de visible avant la fin");
    assert_eq!(finish(&server, &token, &session).await.status(), StatusCode::CREATED);
    assert_eq!(read_blob(&server, &token, hash).await, data);
    assert_eq!(
        position(&server, &token, &session).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(create(&server, &token, &data).await.status(), StatusCode::NO_CONTENT);
    wait_for_no_tmp(&server).await;

    let response = server
        .commit(
            &token,
            "steam:504230",
            None,
            SnapshotReason::Auto,
            vec![entry("<home>/gros.sav", &data)],
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cut_chunk_keeps_what_arrived_and_wrong_offset_gives_the_right_one() {
    let server = TestServer::start().await;
    let token = server.pair("PC").await;
    let data = content(600_000);
    let session = open(&server, &token, &data).await;

    let stream = tokio_stream::iter(vec![
        Ok::<Bytes, std::io::Error>(Bytes::copy_from_slice(&data[..200_000])),
        Err(std::io::Error::other("coupure réseau")),
    ]);
    let result = server
        .device(&token, Method::PATCH, &format!("/api/v1/uploads/{}", session.id))
        .header(UPLOAD_OFFSET_HEADER, 0)
        .body(reqwest::Body::wrap_stream(stream))
        .send()
        .await;
    assert!(result.is_err() || !result.unwrap().status().is_success());

    let mut resumed = 0;
    for _ in 0..100 {
        let response = position(&server, &token, &session).await;
        assert_eq!(response.status(), StatusCode::OK);
        resumed = response.json::<UploadSession>().await.unwrap().offset;
        if resumed > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(resumed <= 200_000, "{resumed}");

    let wrong = patch(&server, &token, &session, resumed + 1, &data[resumed as usize + 1..]).await;
    assert_eq!(wrong.status(), StatusCode::CONFLICT);
    let body = error(wrong).await;
    assert_eq!(body.code, ErrorCode::UploadOffsetMismatch);
    assert_eq!(body.offset, Some(resumed));
    let early = finish(&server, &token, &session).await;
    assert_eq!(early.status(), StatusCode::CONFLICT);
    assert_eq!(error(early).await.offset, Some(resumed));

    let too_much = patch(
        &server,
        &token,
        &session,
        resumed,
        &[data.as_slice(), b"de trop"].concat()[resumed as usize..],
    )
    .await;
    assert_eq!(too_much.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let rest = patch(&server, &token, &session, resumed, &data[resumed as usize..]).await;
    assert_eq!(rest.status(), StatusCode::OK);
    assert_eq!(finish(&server, &token, &session).await.status(), StatusCode::CREATED);
    assert_eq!(read_blob(&server, &token, Sha256::digest(&data)).await, data);
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_content_keeps_nothing() {
    let server = TestServer::start().await;
    let token = server.pair("PC").await;
    let announced = content(100_000);
    let hash = Sha256::digest(&announced);
    let session = open(&server, &token, &announced).await;
    let mut forged = announced.clone();
    forged[50_000] ^= 1;
    assert_eq!(
        patch(&server, &token, &session, 0, &forged).await.status(),
        StatusCode::OK
    );
    let response = finish(&server, &token, &session).await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(error(response).await.code, ErrorCode::HashMismatch);
    assert_eq!(
        position(&server, &token, &session).await.status(),
        StatusCode::NOT_FOUND
    );
    assert!(missing(&server, &token, hash).await);
    assert!(missing(&server, &token, Sha256::digest(&forged)).await);
    wait_for_no_tmp(&server).await;
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_devices_send_the_same_blob_at_once() {
    let server = TestServer::start().await;
    let pc = server.pair("PC").await;
    let deck = server.pair("Deck").await;
    let data = content(400_000);
    let hash = Sha256::digest(&data);
    let on_pc = open(&server, &pc, &data).await;
    let on_deck = open(&server, &deck, &data).await;
    assert_ne!(on_pc.id, on_deck.id);

    let (a, b) = tokio::join!(
        patch(&server, &pc, &on_pc, 0, &data),
        patch(&server, &deck, &on_deck, 0, &data)
    );
    assert_eq!((a.status(), b.status()), (StatusCode::OK, StatusCode::OK));
    let (a, b) = tokio::join!(finish(&server, &pc, &on_pc), finish(&server, &deck, &on_deck));
    let mut statuses = [a.status(), b.status()];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CREATED]);
    assert_eq!(read_blob(&server, &pc, hash).await, data);
    wait_for_no_tmp(&server).await;
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sessions_belong_to_their_device() {
    let server = TestServer::start().await;
    let pc = server.pair("PC").await;
    let deck = server.pair("Deck").await;
    let data = content(10_000);
    let session = open(&server, &pc, &data).await;
    let path = format!("/api/v1/uploads/{}", session.id);

    assert_eq!(position(&server, &deck, &session).await.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        patch(&server, &deck, &session, 0, &data).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(finish(&server, &deck, &session).await.status(), StatusCode::NOT_FOUND);
    let removed = server.device(&deck, Method::DELETE, &path).send().await.unwrap();
    assert_eq!(removed.status(), StatusCode::NOT_FOUND);
    let admin = server.admin(Method::GET, &path).send().await.unwrap();
    assert_eq!(admin.status(), StatusCode::FORBIDDEN);
    assert_eq!(position(&server, &pc, &session).await.status(), StatusCode::OK);

    let removed = server.device(&pc, Method::DELETE, &path).send().await.unwrap();
    assert_eq!(removed.status(), StatusCode::NO_CONTENT);
    assert_eq!(position(&server, &pc, &session).await.status(), StatusCode::NOT_FOUND);
    wait_for_no_tmp(&server).await;
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn abandoned_sessions_are_cleaned_by_maintenance() {
    let server = TestServer::start().await;
    let token = server.pair("PC").await;
    let data = content(50_000);
    let session = open(&server, &token, &data).await;
    assert_eq!(
        patch(&server, &token, &session, 0, &data[..20_000]).await.status(),
        StatusCode::OK
    );
    assert_eq!(server.tmp_files(), 1);

    let state = &server.server.as_ref().unwrap().state;
    assert_eq!(maintenance::expire_uploads(state, UnixMillis::now()).await, 0);
    let later = UnixMillis(UnixMillis::now().0 + uploads::IDLE_TTL_MS + 1);
    assert_eq!(maintenance::expire_uploads(state, later).await, 1);
    assert_eq!(server.tmp_files(), 0);
    assert_eq!(
        position(&server, &token, &session).await.status(),
        StatusCode::NOT_FOUND
    );
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn limits_on_size_space_and_count() {
    let server = TestServer::start_with(|config| config.max_blob_bytes = 1_000).await;
    let token = server.pair("PC").await;
    let big = create(&server, &token, &content(1_001)).await;
    assert_eq!(big.status(), StatusCode::PAYLOAD_TOO_LARGE);

    let mut first = None;
    for i in 0..=uploads::PER_DEVICE {
        let session = open(&server, &token, &content(100 + i)).await;
        first.get_or_insert(session);
    }
    assert_eq!(
        position(&server, &token, first.as_ref().unwrap()).await.status(),
        StatusCode::NOT_FOUND,
        "la plus ancienne session de l'appareil est abandonnée"
    );
    wait_for_tmp(&server, uploads::PER_DEVICE).await;
    server.stop().await;

    let old = TestServer::start_with(|config| config.resumable_uploads = false).await;
    let token = old.pair("PC").await;
    let info: ServerInfo = old
        .client
        .get(old.url("/api/v1/info"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!info.supports(ServerFeature::ResumableUploads));
    let response = create(&old, &token, &content(10)).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    old.stop().await;

    let full = TestServer::start_with(|config| config.min_free_bytes = u64::MAX / 4).await;
    let token = full.pair("PC").await;
    let response = create(&full, &token, &content(10)).await;
    assert_eq!(response.status(), StatusCode::INSUFFICIENT_STORAGE);
    assert_eq!(full.tmp_files(), 0);
    full.stop().await;
}
