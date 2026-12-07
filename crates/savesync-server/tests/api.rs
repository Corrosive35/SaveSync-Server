mod common;

use std::io::Read;
use std::time::Duration;

use bytes::Bytes;
use common::{ADMIN_KEY, TestServer, client, count_files, entry, tls_config};
use reqwest::{Method, StatusCode, header};
use savesync_core::Sha256;
use savesync_core::api::{
    ConflictBody, CreateSnapshotResponse, DeviceList, ErrorBody, ErrorCode, GameList, GameSummary, MissingBlobsRequest,
    MissingBlobsResponse, PairConfirmRequest, PairRequest, PairResponse, PairStatus, Platform, ServerFeature,
    ServerInfo, SnapshotDetail, SnapshotList, SnapshotSummary,
};
use savesync_core::pairing::{PairingNonce, VerificationCode};
use savesync_core::snapshot::{SnapshotManifest, SnapshotReason};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn error_code(response: reqwest::Response) -> ErrorCode {
    response.json::<ErrorBody>().await.unwrap().code
}

#[tokio::test(flavor = "multi_thread")]
async fn info_healthz_and_web_ui() {
    let server = TestServer::start().await;
    let health = server.client.get(server.url("/healthz")).send().await.unwrap();
    assert_eq!(health.status(), StatusCode::OK);
    assert_eq!(health.text().await.unwrap(), "ok");

    let (discovering, seen) = client(None);
    let info: ServerInfo = discovering
        .get(server.url("/api/v1/info"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(info.api_version, 1);
    assert_eq!(info.manifest_format_version, 1);
    assert_eq!(info.name, "Test");
    assert_eq!(Some(info.tls_fingerprint), *seen.lock().unwrap());
    assert!(info.supports(ServerFeature::WinRegistry));

    let (wrong, _) = client(Some(savesync_core::pairing::CertFingerprint::from_der(b"autre")));
    assert!(wrong.get(server.url("/api/v1/info")).send().await.is_err());

    let page = server.client.get(server.url("/")).send().await.unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    assert!(
        page.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .contains("frame-ancestors 'none'")
    );
    assert!(page.text().await.unwrap().contains("Versions à garder"));
    assert_eq!(
        server.client.get(server.url("/app.js")).send().await.unwrap().status(),
        StatusCode::OK
    );

    let unknown = server.client.get(server.url("/api/v1/nope")).send().await.unwrap();
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
    assert_eq!(error_code(unknown).await, ErrorCode::NotFound);
    server.stop().await;
}

async fn tls_stream(server: &TestServer, alpn: &[u8]) -> tokio_rustls::client::TlsStream<tokio::net::TcpStream> {
    let (config, _) = tls_config(Some(server.fingerprint()), &[alpn]);
    let tcp = tokio::net::TcpStream::connect(server.server.as_ref().unwrap().local_addr)
        .await
        .unwrap();
    tokio_rustls::TlsConnector::from(std::sync::Arc::new(config))
        .connect("localhost".try_into().unwrap(), tcp)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn slow_or_silent_http1_clients_are_disconnected() {
    let server = TestServer::start_with(|config| config.header_read_timeout = Duration::from_millis(300)).await;

    let mut quick = tls_stream(&server, b"http/1.1").await;
    quick
        .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut response = Vec::new();
    let _ = quick.read_to_end(&mut response).await;
    assert!(
        response.starts_with(b"HTTP/1.1 200"),
        "{}",
        String::from_utf8_lossy(&response)
    );

    let mut slow = tls_stream(&server, b"http/1.1").await;
    slow.write_all(b"GET /healthz HTTP/1.1\r\nHost: loc").await.unwrap();
    let mut silent = tls_stream(&server, b"http/1.1").await;
    for (name, stream) in [("en-têtes incomplets", &mut slow), ("rien envoyé", &mut silent)] {
        let mut rest = Vec::new();
        let closed = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut rest)).await;
        assert!(closed.is_ok(), "connexion gardée ouverte : {name}");
        assert!(rest.is_empty(), "{name}");
    }

    let health = server.client.get(server.url("/healthz")).send().await.unwrap();
    assert_eq!(health.status(), StatusCode::OK, "HTTP/2 servi normalement");
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn authentication_is_required() {
    let server = TestServer::start().await;
    for (method, path) in [
        (Method::GET, "/api/v1/games"),
        (Method::GET, "/api/v1/devices"),
        (Method::POST, "/api/v1/blobs/missing"),
        (Method::GET, "/api/v1/pairing-requests"),
        (Method::GET, "/admin/api/status"),
    ] {
        let response = server.client.request(method, server.url(path)).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
    }
    let fake = format!("sst_{}", "ab".repeat(32));
    let response = server.device(&fake, Method::GET, "/api/v1/games").send().await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let response = server
        .admin(Method::POST, "/api/v1/games/steam:620/snapshots")
        .json(&json!({"parent": null, "reason": "auto", "captured_at_ms": 0, "entries": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_end_to_end() {
    let server = TestServer::start().await;
    let (app, seen) = client(None);

    let nonce = PairingNonce::generate().unwrap();
    let response = app
        .post(server.url("/api/v1/pair"))
        .json(&PairRequest {
            device_name: "Steam Deck".into(),
            platform: Platform::SteamOs,
            app_version: "0.1.0".into(),
            nonce_commitment: nonce.commitment(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let pair: PairResponse = response.json().await.unwrap();
    let id = pair.request_id;
    let status: PairStatus = app
        .get(server.url(&format!("/api/v1/pair/{id}")))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(matches!(status, PairStatus::AwaitingConfirmation { .. }));
    let list: savesync_core::api::PairingRequestList = server
        .admin(Method::GET, "/api/v1/pairing-requests")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(list.requests.is_empty());

    let status: PairStatus = app
        .post(server.url(&format!("/api/v1/pair/{id}/confirm")))
        .json(&PairConfirmRequest { client_nonce: nonce })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(matches!(status, PairStatus::Pending { .. }));
    let fingerprint_seen_by_app = seen.lock().unwrap().unwrap();
    let app_code = VerificationCode::derive(&fingerprint_seen_by_app, &nonce, &pair.server_nonce);
    let list: savesync_core::api::PairingRequestList = server
        .admin(Method::GET, "/api/v1/pairing-requests")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list.requests.len(), 1);
    assert_eq!(list.requests[0].verification_code, app_code);
    assert_eq!(list.requests[0].device_name, "Steam Deck");
    assert_eq!(list.requests[0].platform, Platform::SteamOs);

    let again = app
        .post(server.url(&format!("/api/v1/pair/{id}/confirm")))
        .json(&PairConfirmRequest { client_nonce: nonce })
        .send()
        .await
        .unwrap();
    assert_eq!(again.status(), StatusCode::BAD_REQUEST);

    let approve = server
        .admin(Method::POST, &format!("/api/v1/pairing-requests/{id}/approve"))
        .send()
        .await
        .unwrap();
    assert_eq!(approve.status(), StatusCode::NO_CONTENT);
    let status: PairStatus = app
        .get(server.url(&format!("/api/v1/pair/{id}")))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let PairStatus::Approved { device_id, token } = status else {
        panic!("jeton attendu : {status:?}");
    };
    let status: PairStatus = app
        .get(server.url(&format!("/api/v1/pair/{id}")))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status, PairStatus::Expired, "le jeton n'est remis qu'une fois");

    let token = token.expose_secret().to_owned();
    let devices: DeviceList = server
        .device(&token, Method::GET, "/api/v1/devices")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(devices.devices.len(), 1);
    assert_eq!(devices.devices[0].id, device_id);
    assert!(devices.devices[0].is_current);
    assert!(devices.devices[0].last_seen_at_ms.is_some());

    let other = PairingNonce::generate().unwrap();
    let pair2: PairResponse = app
        .post(server.url("/api/v1/pair"))
        .json(&PairRequest {
            device_name: "Intrus".into(),
            platform: Platform::Windows,
            app_version: "0.1.0".into(),
            nonce_commitment: other.commitment(),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let wrong = app
        .post(server.url(&format!("/api/v1/pair/{}/confirm", pair2.request_id)))
        .json(&PairConfirmRequest {
            client_nonce: PairingNonce::generate().unwrap(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), StatusCode::BAD_REQUEST);
    assert_eq!(error_code(wrong).await, ErrorCode::PairingInvalid);
    let status: PairStatus = app
        .get(server.url(&format!("/api/v1/pair/{}", pair2.request_id)))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status, PairStatus::Rejected);

    let third = PairingNonce::generate().unwrap();
    let pair3: PairResponse = app
        .post(server.url("/api/v1/pair"))
        .json(&PairRequest {
            device_name: "PC Salon".into(),
            platform: Platform::Windows,
            app_version: "0.1.0".into(),
            nonce_commitment: third.commitment(),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let reject = server
        .device(
            &token,
            Method::POST,
            &format!("/api/v1/pairing-requests/{}/reject", pair3.request_id),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(reject.status(), StatusCode::NO_CONTENT);
    let status: PairStatus = app
        .get(server.url(&format!("/api/v1/pair/{}", pair3.request_id)))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status, PairStatus::Rejected);

    let revoke = server
        .admin(Method::DELETE, &format!("/api/v1/devices/{device_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(revoke.status(), StatusCode::NO_CONTENT);
    let response = server
        .device(&token, Method::GET, "/api/v1/devices")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let devices: DeviceList = server
        .admin(Method::GET, "/api/v1/devices")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(devices.devices.is_empty());
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_is_rate_limited() {
    let server = TestServer::start().await;
    let mut statuses = Vec::new();
    for _ in 0..12 {
        let response = server
            .client
            .post(server.url("/api/v1/pair"))
            .json(&PairRequest {
                device_name: "Spam".into(),
                platform: Platform::Linux,
                app_version: "0.1.0".into(),
                nonce_commitment: Sha256::digest(b"x"),
            })
            .send()
            .await
            .unwrap();
        statuses.push(response.status());
    }
    assert_eq!(statuses.iter().filter(|s| **s == StatusCode::CREATED).count(), 10);
    assert_eq!(statuses.last(), Some(&StatusCode::TOO_MANY_REQUESTS));
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn full_upload_and_verified_download() {
    let server = TestServer::start().await;
    let token = server.pair("PC Salon").await;
    let slot = b"partie en cours, chapitre 7".repeat(500);
    let settings = b"volume=80".to_vec();

    let hashes = vec![Sha256::digest(&slot), Sha256::digest(&settings), Sha256::digest(&slot)];
    let missing: MissingBlobsResponse = server
        .device(&token, Method::POST, "/api/v1/blobs/missing")
        .json(&MissingBlobsRequest { blobs: hashes.clone() })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        missing.missing,
        vec![hashes[0], hashes[1]],
        "ordre de la demande, sans doublon"
    );

    for (hash, content) in [(hashes[0], &slot), (hashes[1], &settings)] {
        let response = server
            .device(&token, Method::PUT, &format!("/api/v1/blobs/{hash}"))
            .body(content.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
    }
    let again = server
        .device(&token, Method::PUT, &format!("/api/v1/blobs/{}", hashes[1]))
        .body(settings.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(again.status(), StatusCode::OK);

    let entries = vec![
        entry("<winLocalAppData>/Celeste/Saves/settings.celeste", &settings),
        entry("<winLocalAppData>/Celeste/Saves/0.celeste", &slot),
    ];
    let response = server
        .commit(&token, "steam:504230", None, SnapshotReason::Auto, entries)
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let created: CreateSnapshotResponse = response.json().await.unwrap();
    assert_eq!(created.snapshot.seq, 1);
    assert_eq!(created.head, created.snapshot.id);
    assert!(!created.needs_review);
    assert_eq!(created.snapshot.file_count, 2);
    assert_eq!(created.snapshot.total_size, (slot.len() + settings.len()) as u64);
    assert_eq!(created.snapshot.device_name.as_deref(), Some("PC Salon"));

    let response = server
        .device(&token, Method::GET, "/api/v1/games")
        .send()
        .await
        .unwrap();
    let etag = response.headers()[header::ETAG].to_str().unwrap().to_owned();
    let games: GameList = response.json().await.unwrap();
    assert_eq!(games.games.len(), 1);
    assert_eq!(games.games[0].name, "Celeste");
    assert_eq!(games.games[0].keep_last, 20);
    assert_eq!(games.games[0].head.as_ref().unwrap().id, created.snapshot.id);
    let unchanged = server
        .device(&token, Method::GET, "/api/v1/games")
        .header(header::IF_NONE_MATCH, &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(unchanged.status(), StatusCode::NOT_MODIFIED);

    let base = format!("/api/v1/games/steam:504230/snapshots/{}", created.snapshot.id);
    let detail: SnapshotDetail = server
        .device(&token, Method::GET, &base)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(detail.manifest.entries.len(), 2);
    assert_eq!(
        detail.manifest.entries[0].path.as_str(),
        "<winLocalAppData>/Celeste/Saves/0.celeste"
    );
    let manifest_bytes = server
        .device(
            &token,
            Method::GET,
            &format!("/api/v1/blobs/{}", created.snapshot.manifest_sha256),
        )
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(Sha256::digest(&manifest_bytes), created.snapshot.manifest_sha256);
    assert_eq!(
        SnapshotManifest::from_canonical_json(&manifest_bytes).unwrap(),
        detail.manifest
    );

    let response = server
        .device(&token, Method::GET, &format!("/api/v1/blobs/{}", hashes[0]))
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.headers()[header::ETAG].to_str().unwrap(),
        format!("\"{}\"", hashes[0])
    );
    let body = response.bytes().await.unwrap();
    assert_eq!(Sha256::digest(&body), hashes[0]);
    let partial = server
        .device(&token, Method::GET, &format!("/api/v1/blobs/{}", hashes[0]))
        .header(header::RANGE, "bytes=10-19")
        .send()
        .await
        .unwrap();
    assert_eq!(partial.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        partial.headers()[header::CONTENT_RANGE].to_str().unwrap(),
        format!("bytes 10-19/{}", slot.len())
    );
    assert_eq!(partial.bytes().await.unwrap(), Bytes::copy_from_slice(&slot[10..20]));
    let outside = server
        .device(&token, Method::GET, &format!("/api/v1/blobs/{}", hashes[1]))
        .header(header::RANGE, "bytes=1000-")
        .send()
        .await
        .unwrap();
    assert_eq!(outside.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    let unknown = server
        .device(
            &token,
            Method::GET,
            &format!("/api/v1/blobs/{}", Sha256::digest(b"inconnu")),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);

    let zip_bytes = server
        .admin(Method::GET, &format!("{base}/zip"))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zip_bytes.to_vec())).unwrap();
    let mut names: Vec<String> = archive.file_names().map(|name| name.unwrap().into_owned()).collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            "manifest.json",
            "winLocalAppData/Celeste/Saves/0.celeste",
            "winLocalAppData/Celeste/Saves/settings.celeste"
        ]
    );
    let mut content = Vec::new();
    archive
        .by_name("winLocalAppData/Celeste/Saves/0.celeste")
        .unwrap()
        .read_to_end(&mut content)
        .unwrap();
    assert_eq!(content, slot);
    let mut manifest = Vec::new();
    archive
        .by_name("manifest.json")
        .unwrap()
        .read_to_end(&mut manifest)
        .unwrap();
    assert_eq!(manifest, manifest_bytes.to_vec());

    let hex = hashes[0].to_hex();
    let on_disk = server.data().join("blobs").join(&hex[0..2]).join(&hex[2..4]).join(&hex);
    assert!(std::fs::metadata(on_disk).unwrap().len() < slot.len() as u64 / 10);
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_or_interrupted_uploads_leave_nothing_visible() {
    let server = TestServer::start().await;
    let token = server.pair("PC").await;
    let content = vec![7u8; 300_000];
    let hash = Sha256::digest(&content);

    let response = server
        .device(&token, Method::PUT, &format!("/api/v1/blobs/{hash}"))
        .body(b"autre chose".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(error_code(response).await, ErrorCode::HashMismatch);

    let first_half = Bytes::copy_from_slice(&content[..150_000]);
    let stream = tokio_stream::iter(vec![
        Ok::<Bytes, std::io::Error>(first_half),
        Err(std::io::Error::other("coupure réseau")),
    ]);
    let result = server
        .device(&token, Method::PUT, &format!("/api/v1/blobs/{hash}"))
        .body(reqwest::Body::wrap_stream(stream))
        .send()
        .await;
    assert!(result.is_err() || !result.unwrap().status().is_success());

    let missing: MissingBlobsResponse = server
        .device(&token, Method::POST, "/api/v1/blobs/missing")
        .json(&MissingBlobsRequest { blobs: vec![hash] })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(missing.missing, vec![hash]);
    let read = server
        .device(&token, Method::GET, &format!("/api/v1/blobs/{hash}"))
        .send()
        .await
        .unwrap();
    assert_eq!(read.status(), StatusCode::NOT_FOUND);
    for _ in 0..50 {
        if server.tmp_files() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(server.tmp_files(), 0);
    assert_eq!(count_files(&server.data().join("blobs")), 0);

    server.upload(&token, &[&content]).await;
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn leftovers_of_a_crash_are_cleaned_at_startup() {
    let dir = tempfile::tempdir().unwrap();
    let tmp = dir.path().join("data/tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    std::fs::write(tmp.join("0e6f-coupure.tmp"), b"moitie d'un blob").unwrap();
    let server = TestServer::start_in(dir, |_| {}).await;
    assert_eq!(server.tmp_files(), 0);
    let info = server.server.as_ref().unwrap().info.clone();
    let dir = server.stop().await;
    let server = TestServer::start_in(dir, |_| {}).await;
    assert_eq!(server.server.as_ref().unwrap().info, info);
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn commit_rules_head_moved_then_conflict() {
    let server = TestServer::start().await;
    let pc = server.pair("PC").await;
    let deck = server.pair("Deck").await;
    let key = "nonsteam:celeste";
    server.upload(&pc, &[b"pc v1", b"deck v1", b"pc v2", b"ancienne"]).await;

    let first: CreateSnapshotResponse = server
        .commit(
            &pc,
            key,
            None,
            SnapshotReason::Auto,
            vec![entry("<home>/save.dat", b"pc v1")],
        )
        .await
        .json()
        .await
        .unwrap();

    let response = server
        .commit(
            &deck,
            key,
            None,
            SnapshotReason::Auto,
            vec![entry("<home>/save.dat", b"deck v1")],
        )
        .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let conflict: ConflictBody = response.json().await.unwrap();
    assert_eq!(conflict.code, ErrorCode::HeadMoved);
    assert_eq!(conflict.head.id, first.snapshot.id);

    let response = server
        .commit(
            &deck,
            key,
            None,
            SnapshotReason::Conflict,
            vec![entry("<home>/save.dat", b"deck v1")],
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let second: CreateSnapshotResponse = response.json().await.unwrap();
    assert_eq!(second.snapshot.seq, 2);
    assert_eq!(second.head, second.snapshot.id);
    assert!(second.needs_review);

    let response = server
        .commit(
            &pc,
            key,
            Some(first.snapshot.id),
            SnapshotReason::Manual,
            vec![entry("<home>/save.dat", b"pc v2")],
        )
        .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);

    let response = server
        .commit(
            &pc,
            key,
            Some(first.snapshot.id),
            SnapshotReason::PreRestore,
            vec![entry("<home>/save.dat", b"ancienne")],
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let copy: CreateSnapshotResponse = response.json().await.unwrap();
    assert_eq!(copy.snapshot.seq, 3);
    assert_eq!(copy.head, second.snapshot.id);

    let response = server
        .commit(
            &pc,
            key,
            Some(second.snapshot.id),
            SnapshotReason::Auto,
            vec![entry("<home>/save.dat", b"pc v2")],
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let fourth: CreateSnapshotResponse = response.json().await.unwrap();
    assert_eq!(fourth.head, fourth.snapshot.id);
    assert!(
        fourth.needs_review,
        "reste « À vérifier » jusqu'à ce que l'utilisateur regarde"
    );

    let game: GameSummary = server
        .device(&pc, Method::PATCH, &format!("/api/v1/games/{key}"))
        .json(&json!({ "needs_review": false }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!game.needs_review);
    assert_eq!(game.snapshot_count, 4);

    let list: SnapshotList = server
        .device(&pc, Method::GET, &format!("/api/v1/games/{key}/snapshots?limit=2"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list.snapshots.iter().map(|s| s.seq).collect::<Vec<_>>(), vec![4, 3]);
    let list: SnapshotList = server
        .device(&pc, Method::GET, &format!("/api/v1/games/{key}/snapshots?before_seq=3"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list.snapshots.iter().map(|s| s.seq).collect::<Vec<_>>(), vec![2, 1]);
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn commit_validation() {
    let server = TestServer::start().await;
    let token = server.pair("PC").await;
    let response = server
        .commit(
            &token,
            "steam:620",
            None,
            SnapshotReason::Auto,
            vec![entry("<home>/a", b"jamais envoye")],
        )
        .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body: ErrorBody = response.json().await.unwrap();
    assert_eq!(body.code, ErrorCode::MissingBlobs);
    assert_eq!(body.missing, vec![Sha256::digest(b"jamais envoye")]);

    server.upload(&token, &[b"a"]).await;
    let response = server
        .commit(
            &token,
            "steam:620",
            None,
            SnapshotReason::Auto,
            vec![entry("<home>/a", b"a"), entry("<home>/a", b"a")],
        )
        .await;
    assert_eq!(error_code(response).await, ErrorCode::InvalidManifest);
    let mut wrong_size = entry("<home>/a", b"a");
    wrong_size.size = 99;
    let response = server
        .commit(&token, "steam:620", None, SnapshotReason::Auto, vec![wrong_size])
        .await;
    assert_eq!(error_code(response).await, ErrorCode::InvalidManifest);
    let response = server
        .device(&token, Method::POST, "/api/v1/games/steam:620/snapshots")
        .json(
            &json!({"parent": null, "reason": "auto", "captured_at_ms": 0, "entries": [
                {"path": "<home>/../etc/passwd", "sha256": Sha256::digest(b"a"), "size": 1, "mtime_ms": 0}
            ]}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(error_code(response).await, ErrorCode::InvalidPath);
    let response = server
        .device(&token, Method::POST, "/api/v1/games/steam:0620/snapshots")
        .json(&json!({"parent": null, "reason": "auto", "captured_at_ms": 0, "entries": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(error_code(response).await, ErrorCode::InvalidGameKey);
    let response = server
        .device(&token, Method::POST, "/api/v1/games/steam:620/snapshots")
        .json(&json!({"parent": null, "reason": "from_the_future", "captured_at_ms": 0, "entries": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(error_code(response).await, ErrorCode::InvalidManifest);
    let games: GameList = server
        .device(&token, Method::GET, "/api/v1/games")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(games.games.is_empty(), "aucun commit refusé ne crée de jeu");
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn registry_entries_are_checked() {
    let server = TestServer::start().await;
    let token = server.pair("PC").await;
    server.upload(&token, &[b"reg", b"future"]).await;
    let accepted = server
        .commit(
            &token,
            "steam:620",
            None,
            SnapshotReason::Auto,
            vec![
                entry("<winRegistry>/HKEY_CURRENT_USER/Software/Valve/Portal 2.reg", b"reg"),
                entry("<futureToken>/x", b"future"),
            ],
        )
        .await;
    assert_eq!(accepted.status(), StatusCode::CREATED, "un jeton inconnu reste accepté");
    let head = accepted.json::<CreateSnapshotResponse>().await.unwrap().head;
    for refused in [
        "<winRegistry>/HKEY_CURRENT_USER/Software/Microsoft/Windows/CurrentVersion/Run.reg",
        "<winRegistry>/HKEY_CURRENT_USER/Software/Classes/exefile.reg",
        "<winRegistry>/HKEY_CURRENT_USER/Software/Microsoft/SystemCertificates/Root.reg",
        "<winRegistry>/HKEY_CURRENT_USER/Software/WOW6432NODE/Microsoft/Windows/CurrentVersion/Run.reg",
        "<winRegistry>/HKEY_LOCAL_MACHINE/Software/Valve/Portal 2.reg",
        "<winRegistry>/HKEY_CURRENT_USER/Software/Valve/Portal 2",
        "<winRegistry>/HKEY_CURRENT_USER/Software.reg",
    ] {
        let response = server
            .commit(
                &token,
                "steam:620",
                Some(head),
                SnapshotReason::Auto,
                vec![entry(refused, b"reg")],
            )
            .await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
        assert_eq!(error_code(response).await, ErrorCode::InvalidPath, "{refused}");
    }
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn retention_pinning_and_garbage_collection() {
    let server = TestServer::start().await;
    let token = server.pair("PC").await;
    let key = "steam:620";
    let shared: &[u8] = b"options communes";
    let slots: Vec<Vec<u8>> = (1..=4).map(|i| format!("partie {i}").into_bytes()).collect();
    let mut parent = None;
    let mut created = Vec::new();
    for (i, slot) in slots.iter().enumerate() {
        server.upload(&token, &[shared, slot]).await;
        let response: CreateSnapshotResponse = server
            .commit(
                &token,
                key,
                parent,
                SnapshotReason::Auto,
                vec![entry("<home>/options", shared), entry("<home>/slot", slot)],
            )
            .await
            .json()
            .await
            .unwrap();
        parent = Some(response.snapshot.id);
        created.push(response.snapshot);
        if i == 1 {
            let pinned: SnapshotSummary = server
                .device(
                    &token,
                    Method::PATCH,
                    &format!("/api/v1/games/{key}/snapshots/{}", response.head),
                )
                .json(&json!({ "pinned": true, "label": "avant le boss" }))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert!(pinned.pinned);
            assert_eq!(pinned.label.as_deref(), Some("avant le boss"));
        }
    }

    let refused = server
        .device(&token, Method::PATCH, &format!("/api/v1/games/{key}"))
        .json(&json!({ "keep_last": 2 }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        refused.status(),
        StatusCode::FORBIDDEN,
        "un appareil ne réduit pas la rétention"
    );
    let game: GameSummary = server
        .admin(Method::PATCH, &format!("/api/v1/games/{key}"))
        .json(&json!({ "keep_last": 2 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(game.keep_last, 2);
    assert_eq!(game.snapshot_count, 3);
    let list: SnapshotList = server
        .device(&token, Method::GET, &format!("/api/v1/games/{key}/snapshots"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list.snapshots.iter().map(|s| s.seq).collect::<Vec<_>>(), vec![4, 3, 2]);

    let report: serde_json::Value = server
        .admin(Method::POST, "/admin/api/gc")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(report["deleted_blobs"], 2, "{report}");
    let probe = vec![
        Sha256::digest(&slots[0]),
        created[0].manifest_sha256,
        Sha256::digest(shared),
        Sha256::digest(&slots[1]),
        created[3].manifest_sha256,
    ];
    let missing: MissingBlobsResponse = server
        .device(&token, Method::POST, "/api/v1/blobs/missing")
        .json(&MissingBlobsRequest { blobs: probe.clone() })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(missing.missing, probe[..2].to_vec());

    server.upload(&token, &[b"autre jeu 1", b"autre jeu 2"]).await;
    let first: CreateSnapshotResponse = server
        .commit(
            &token,
            "steam:70",
            None,
            SnapshotReason::Auto,
            vec![entry("<home>/s", b"autre jeu 1")],
        )
        .await
        .json()
        .await
        .unwrap();
    server
        .commit(
            &token,
            "steam:70",
            Some(first.head),
            SnapshotReason::Auto,
            vec![entry("<home>/s", b"autre jeu 2")],
        )
        .await;
    let updated: serde_json::Value = server
        .admin(Method::PUT, "/admin/api/settings")
        .json(&json!({ "default_keep_last": 1 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated["deleted_snapshots"], 1);
    let other: GameSummary = server
        .device(&token, Method::GET, "/api/v1/games/steam:70")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!((other.keep_last, other.snapshot_count), (1, 1));
    let celeste: GameSummary = server
        .device(&token, Method::GET, &format!("/api/v1/games/{key}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(celeste.keep_last, 2, "réglage propre au jeu conservé");
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn aliases_point_to_the_same_game() {
    let server = TestServer::start().await;
    let token = server.pair("PC").await;
    server.upload(&token, &[b"x"]).await;
    for key in ["steam:504230", "steam:70"] {
        let response = server
            .commit(&token, key, None, SnapshotReason::Auto, vec![entry("<home>/x", b"x")])
            .await;
        assert_eq!(response.status(), StatusCode::CREATED);
    }
    let game: GameSummary = server
        .device(&token, Method::PATCH, "/api/v1/games/steam:504230")
        .json(&json!({ "name": "Celeste (Steam)", "aliases": ["nonsteam:celeste"] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(game.name, "Celeste (Steam)");
    let via_alias: GameSummary = server
        .device(&token, Method::GET, "/api/v1/games/nonsteam:celeste")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(via_alias.key.to_string(), "steam:504230");
    assert_eq!(via_alias.aliases.len(), 1);
    let response = server
        .commit(
            &token,
            "nonsteam:celeste",
            Some(game.head.unwrap().id),
            SnapshotReason::Auto,
            vec![entry("<home>/x", b"x")],
        )
        .await;
    let created: CreateSnapshotResponse = response.json().await.unwrap();
    assert_eq!(created.snapshot.game.to_string(), "steam:504230");
    assert_eq!(created.snapshot.seq, 2);
    let response = server
        .device(&token, Method::PATCH, "/api/v1/games/steam:70")
        .json(&json!({ "aliases": ["nonsteam:celeste"] }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(error_code(response).await, ErrorCode::AliasInUse);
    let response = server
        .device(&token, Method::GET, "/api/v1/games/gog:1")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn admin_session_cookie() {
    let server = TestServer::start().await;
    let login = |key: &str| {
        server
            .client
            .post(server.url("/admin/login"))
            .json(&json!({ "key": key }))
            .send()
    };
    assert_eq!(login("mauvaise").await.unwrap().status(), StatusCode::UNAUTHORIZED);
    let response = login(&ADMIN_KEY.to_uppercase()).await.unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap().to_owned();
    assert!(cookie.contains("HttpOnly") && cookie.contains("Secure") && cookie.contains("SameSite=Strict"));
    let session = cookie.split(';').next().unwrap().to_owned();

    let status: serde_json::Value = server
        .client
        .get(server.url("/admin/api/status"))
        .header(header::COOKIE, &session)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["default_keep_last"], 20);
    assert_eq!(status["server"]["name"], "Test");

    let without = server
        .client
        .put(server.url("/admin/api/settings"))
        .header(header::COOKIE, &session)
        .json(&json!({ "default_keep_last": 5 }))
        .send()
        .await
        .unwrap();
    assert_eq!(without.status(), StatusCode::FORBIDDEN);
    let with = server
        .client
        .put(server.url("/admin/api/settings"))
        .header(header::COOKIE, &session)
        .header("X-SaveSync-Admin", "1")
        .json(&json!({ "default_keep_last": 5 }))
        .send()
        .await
        .unwrap();
    assert_eq!(with.status(), StatusCode::OK);

    let logout = server
        .client
        .post(server.url("/admin/logout"))
        .header(header::COOKIE, &session)
        .send()
        .await
        .unwrap();
    assert_eq!(logout.status(), StatusCode::NO_CONTENT);
    let after = server
        .client
        .get(server.url("/admin/api/status"))
        .header(header::COOKIE, &session)
        .send()
        .await
        .unwrap();
    assert_eq!(after.status(), StatusCode::UNAUTHORIZED);
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn full_disk_answers_507() {
    let server = TestServer::start_with(|config| config.min_free_bytes = u64::MAX / 4).await;
    let token = server.pair("PC").await;
    let response = server
        .device(&token, Method::PUT, &format!("/api/v1/blobs/{}", Sha256::digest(b"x")))
        .body(b"x".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::INSUFFICIENT_STORAGE);
    assert_eq!(error_code(response).await, ErrorCode::InsufficientStorage);
    assert_eq!(server.tmp_files(), 0);
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_to_start_without_a_mounted_volume() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("data")).unwrap();
    let mut config = savesync_server::Config::for_tests(dir.path().join("data"));
    config.allow_unmounted = false;
    let result = savesync_server::start(config).await;
    if cfg!(target_os = "linux") {
        let error = result.err().expect("démarrage refusé").to_string();
        assert!(error.contains("SAVESYNC_ALLOW_UNMOUNTED"), "{error}");
    } else if let Ok(server) = result {
        server.shutdown().await.unwrap();
    }
}
