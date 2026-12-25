mod common;

use common::{TestServer, entry};
use reqwest::{Method, StatusCode, header};
use savesync_core::api::{CreateSnapshotResponse, GameSummary, ServerFeature, ServerInfo};
use savesync_core::snapshot::SnapshotReason;
use savesync_core::{LocationSource, SaveLocationKind};
use serde_json::{Value, json};

const GEO: &str = "<winAppData>/Geoplanetical/saves/*.gsav";

async fn save(server: &TestServer, token: &str, key: &str, content: &[u8]) -> CreateSnapshotResponse {
    server.upload(token, &[content]).await;
    let response = server
        .commit(token, key, None, SnapshotReason::Auto, vec![entry("<home>/s", content)])
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    response.json().await.unwrap()
}

async fn patch(server: &TestServer, token: &str, key: &str, body: Value) -> reqwest::Response {
    server
        .device(token, Method::PATCH, &format!("/api/v1/games/{key}"))
        .json(&body)
        .send()
        .await
        .unwrap()
}

async fn summary(response: reqwest::Response) -> GameSummary {
    let status = response.status();
    let text = response.text().await.unwrap();
    assert_eq!(status, StatusCode::OK, "{text}");
    serde_json::from_str(&text).unwrap()
}

async fn error_code(response: reqwest::Response, status: StatusCode) -> String {
    assert_eq!(response.status(), status);
    let body: Value = response.json().await.unwrap();
    body["code"].as_str().unwrap().to_owned()
}

fn add(pattern: &str, source: &str, confirmed: bool) -> Value {
    json!({ "add_save_locations": [{ "pattern": pattern, "kind": "save", "source": source, "confirmed": confirmed }] })
}

async fn games_etag(server: &TestServer) -> String {
    let response = server.admin(Method::GET, "/api/v1/games").send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response.headers()[header::ETAG].to_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_locations_are_added_without_loss() {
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
    assert!(info.supports(ServerFeature::SaveLocations));

    let pc = server.pair("PC").await;
    let deck = server.pair("Deck").await;
    save(&server, &pc, "steam:1", b"un").await;
    let before = games_etag(&server).await;
    let game = summary(patch(&server, &pc, "steam:1", json!({ "needs_review": false })).await).await;
    assert!(game.save_locations.is_empty());

    let (a, b) = tokio::join!(
        patch(&server, &pc, "steam:1", add(GEO, "manifest", false)),
        patch(
            &server,
            &deck,
            "steam:1",
            add("<home>/.local/share/Geo/saves/*.gsav", "steam_cloud", true)
        ),
    );
    summary(a).await;
    summary(b).await;
    let game = summary(patch(&server, &deck, "steam:1", add(GEO, "steam_cloud", true)).await).await;
    let patterns: Vec<&str> = game.save_locations.iter().map(|l| l.pattern.as_str()).collect();
    assert_eq!(
        patterns,
        ["<home>/.local/share/Geo/saves/*.gsav", GEO],
        "union des deux appareils"
    );
    let geo = &game.save_locations[1];
    assert!(geo.confirmed, "confirmé par le second ajout");
    assert_eq!(geo.source, LocationSource::Manifest, "origine du premier ajout gardée");
    assert_eq!(geo.kind, SaveLocationKind::Save);
    assert!(geo.added_by.is_some());

    let game = summary(patch(&server, &pc, "steam:1", add(GEO, "manifest", false)).await).await;
    assert!(game.save_locations[1].confirmed, "jamais déconfirmé par un ajout");

    let after = games_etag(&server).await;
    assert_ne!(before, after, "l'ETag suit les emplacements");
    let cached = server
        .admin(Method::GET, "/api/v1/games")
        .header(header::IF_NONE_MATCH, &after)
        .send()
        .await
        .unwrap();
    assert_eq!(cached.status(), StatusCode::NOT_MODIFIED);

    let game = summary(
        patch(
            &server,
            &deck,
            "steam:1",
            json!({ "remove_save_locations": ["<winAppData>/Absent/*.sav", "<home>/.local/share/Geo/saves/*.gsav"] }),
        )
        .await,
    )
    .await;
    assert_eq!(game.save_locations.len(), 1, "un motif absent se retire sans erreur");

    let both = json!({
        "add_save_locations": [{ "pattern": "<winAppData>/Jeu/x", "kind": "ignore", "source": "user", "confirmed": true }],
        "remove_save_locations": ["<winAppData>/Jeu/x"]
    });
    let game = summary(patch(&server, &pc, "steam:1", both).await).await;
    assert_eq!(
        game.save_locations.len(),
        2,
        "retirer puis ajouter le même motif le garde"
    );
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn dangerous_or_excessive_locations_are_refused() {
    let server = TestServer::start().await;
    let pc = server.pair("PC").await;
    save(&server, &pc, "steam:1", b"un").await;
    for pattern in [
        "<home>/**",
        "<winDocuments>/*",
        "<home>/.bashrc",
        "<home>/.config/autostart/x.desktop",
        "<winDocuments>/Coffre/*.kdbx",
        "<winRegistry>/HKEY_CURRENT_USER/Software/Martin Prikryl/WinSCP 2.reg",
        "<home>/../etc/passwd",
    ] {
        let response = patch(&server, &pc, "steam:1", add(pattern, "user", true)).await;
        assert_eq!(
            error_code(response, StatusCode::UNPROCESSABLE_ENTITY).await,
            "invalid_path",
            "{pattern}"
        );
    }
    let unknown = json!({ "add_save_locations": [{ "pattern": GEO, "kind": "mirror", "source": "user" }] });
    assert_eq!(
        error_code(patch(&server, &pc, "steam:1", unknown).await, StatusCode::BAD_REQUEST).await,
        "bad_request"
    );

    let many: Vec<Value> = (0..30)
        .map(|n| json!({ "pattern": format!("<winAppData>/Jeu/slot{n}.sav"), "kind": "save", "source": "learned" }))
        .collect();
    let game = summary(patch(&server, &pc, "steam:1", json!({ "add_save_locations": many })).await).await;
    assert_eq!(game.save_locations.len(), 30);
    let extra = json!({ "add_save_locations": [
        { "pattern": "<winAppData>/Jeu/a.sav", "kind": "save", "source": "learned" },
        { "pattern": "<winAppData>/Jeu/b.sav", "kind": "save", "source": "learned" },
        { "pattern": "<winAppData>/Jeu/c.sav", "kind": "save", "source": "learned" },
    ]});
    let response = patch(&server, &pc, "steam:1", extra).await;
    assert_eq!(error_code(response, StatusCode::CONFLICT).await, "too_many_locations");
    let game = summary(patch(&server, &pc, "steam:1", add("<winAppData>/Jeu/a.sav", "user", true)).await).await;
    assert_eq!(game.save_locations.len(), 31, "rien gardé du refus, 32 reste permis");
    let game = summary(patch(&server, &pc, "steam:1", add("<winAppData>/Jeu/slot0.sav", "user", true)).await).await;
    assert_eq!(game.save_locations.len(), 31);

    let response = patch(&server, &pc, "steam:404", add(GEO, "user", true)).await;
    assert_eq!(error_code(response, StatusCode::NOT_FOUND).await, "not_found");
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn merged_games_keep_every_location() {
    let server = TestServer::start().await;
    let pc = server.pair("PC").await;
    let deck = server.pair("Deck").await;
    save(&server, &pc, "steam:1", b"pc").await;
    save(&server, &deck, "nonsteam:geoplanetical", b"deck").await;
    summary(patch(&server, &pc, "steam:1", add(GEO, "manifest", false)).await).await;
    let both = json!({ "add_save_locations": [
        { "pattern": GEO, "kind": "save", "source": "steam_cloud", "confirmed": true },
        { "pattern": "<xdgData>/Geo/x.sav", "kind": "device_local", "source": "user", "confirmed": true },
    ]});
    summary(patch(&server, &deck, "nonsteam:geoplanetical", both).await).await;
    let merged = summary(
        server
            .admin(Method::POST, "/admin/api/games/nonsteam:geoplanetical/merge")
            .json(&json!({ "into": "steam:1" }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    let patterns: Vec<(&str, bool)> = merged
        .save_locations
        .iter()
        .map(|l| (l.pattern.as_str(), l.confirmed))
        .collect();
    assert_eq!(patterns, [(GEO, true), ("<xdgData>/Geo/x.sav", true)]);
    assert_eq!(merged.save_locations[1].kind, SaveLocationKind::DeviceLocal);

    let removed = summary(
        server
            .admin(Method::PATCH, "/api/v1/games/steam:1")
            .header("x-savesync-admin", "1")
            .json(&json!({ "remove_save_locations": [GEO] }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(removed.save_locations.len(), 1, "retrait depuis l'interface web");
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn upgrade_from_v0_2_rights_and_archive() {
    let server = TestServer::start().await;
    let pc = server.pair("PC").await;
    let other = server.pair("Autre").await;
    save(&server, &pc, "steam:1", b"un").await;
    let dir = server.stop().await;
    let db_path = dir.path().join("data/savesync.sqlite");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "DROP TABLE game_location_confirmations; DROP TABLE game_locations; PRAGMA user_version = 3;",
        )
        .unwrap();
    }
    let server = TestServer::start_in(dir, |_| {}).await;
    assert!(
        server.data().join("savesync.avant-schema-4").is_file(),
        "copie avant migration"
    );
    let game = summary(patch(&server, &pc, "steam:1", add(GEO, "steam_cloud", true)).await).await;
    assert_eq!(game.snapshot_count, 1);
    assert_eq!(game.save_locations.len(), 1);
    let dir = server.stop().await;

    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "INSERT INTO users (id, name, created_at_ms) VALUES (2, 'autre', 0);
             UPDATE devices SET user_id = 2 WHERE name = 'Autre';",
        )
        .unwrap();
    }
    let server = TestServer::start_in(dir, |_| {}).await;
    let response = patch(
        &server,
        &other,
        "steam:1",
        add("<winAppData>/Autre/x.sav", "user", true),
    )
    .await;
    assert_eq!(error_code(response, StatusCode::NOT_FOUND).await, "not_found");
    let source = server.stop().await;

    let config = savesync_server::Config::for_tests(source.path().join("data"));
    let path = source.path().join("archive.zip");
    let index = savesync_server::archive::export_to_file(&config, &path).unwrap();
    assert_eq!(index.games[0].save_locations.len(), 1);
    let target = tempfile::tempdir().unwrap();
    let config = savesync_server::Config::for_tests(target.path().join("data"));
    savesync_server::archive::import(&config, &path).unwrap();
    let server = TestServer::start_in(target, |_| {}).await;
    let game = summary(server.admin(Method::GET, "/api/v1/games/steam:1").send().await.unwrap()).await;
    assert_eq!(game.save_locations[0].pattern.as_str(), GEO);
    server.stop().await;
}
