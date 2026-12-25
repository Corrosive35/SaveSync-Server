mod common;

use common::{TestServer, entry};
use reqwest::{Method, StatusCode};
use savesync_core::SaveLocationKind;
use savesync_core::api::GameSummary;
use savesync_core::snapshot::SnapshotReason;
use serde_json::{Value, json};

async fn patch(server: &TestServer, token: &str, key: &str, body: Value) -> reqwest::Response {
    server
        .device(token, Method::PATCH, &format!("/api/v1/games/{key}"))
        .json(&body)
        .send()
        .await
        .unwrap()
}

async fn get(server: &TestServer, key: &str) -> GameSummary {
    let response = server
        .admin(Method::GET, &format!("/api/v1/games/{key}"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response.json().await.unwrap()
}

async fn stored(server: &TestServer, key: &str) -> Vec<Value> {
    let response = server
        .admin(Method::GET, &format!("/admin/api/games/{key}/locations"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.unwrap();
    body["locations"].as_array().unwrap().clone()
}

fn loc(pattern: &str, kind: &str, confirmed: bool) -> Value {
    json!({ "pattern": pattern, "kind": kind, "source": "user", "confirmed": confirmed })
}

async fn game(server: &TestServer, token: &str, key: &str, content: &[u8]) {
    server.upload(token, &[content]).await;
    let response = server
        .commit(token, key, None, SnapshotReason::Auto, vec![entry("<home>/s", content)])
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
}

fn patterns(game: &GameSummary) -> Vec<&str> {
    game.save_locations.iter().map(|l| l.pattern.as_str()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn qa_probes() {
    let server = TestServer::start().await;
    let pc = server.pair("PC").await;
    game(&server, &pc, "steam:1", b"un").await;

    let response = patch(
        &server,
        &pc,
        "steam:1",
        json!({ "add_save_locations": [loc("<winAppData>/Jeu/x", "save", true)] }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let replace = json!({
        "remove_save_locations": ["<winAppData>/Jeu/x"],
        "add_save_locations": [loc("<winAppData>/Jeu/x", "ignore", true)] });
    assert_eq!(patch(&server, &pc, "steam:1", replace).await.status(), StatusCode::OK);
    let g = get(&server, "steam:1").await;
    assert_eq!(patterns(&g), ["<winAppData>/Jeu/x"], "P1 : remplacé, pas retiré");
    assert_eq!(g.save_locations[0].kind, SaveLocationKind::Ignore);

    let case = json!({ "add_save_locations": [
        loc("<winAppData>/Jeu/y", "save", true), loc("<winAppData>/JEU/Y", "save", true)] });
    assert_eq!(patch(&server, &pc, "steam:1", case).await.status(), StatusCode::OK);
    let forms = json!({ "add_save_locations": [
        loc("<winAppData>/Je\u{301}/z", "save", true), loc("<winAppData>/J\u{e9}/z", "save", true)] });
    assert_eq!(patch(&server, &pc, "steam:1", forms).await.status(), StatusCode::OK);
    let g = get(&server, "steam:1").await;
    assert_eq!(
        patterns(&g),
        [
            "<winAppData>/JEU/Y",
            "<winAppData>/Jeu/x",
            "<winAppData>/Jeu/y",
            "<winAppData>/J\u{e9}/z"
        ],
        "P2 : la casse compte ; P3 : NFD et NFC ne font qu'un"
    );

    let response = patch(
        &server,
        &pc,
        "steam:1",
        json!({ "remove_save_locations": ["<home>/.ssh/id_rsa", "pas un motif"] }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK, "P4 : tout retrait est accepté");

    game(&server, &pc, "steam:2", b"deux").await;
    let many: Vec<Value> = (0..33)
        .map(|n| loc(&format!("<winAppData>/Jeu/s{n}"), "save", true))
        .collect();
    let response = patch(
        &server,
        &pc,
        "steam:2",
        json!({ "add_save_locations": many, "name": "Renomme" }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT, "P5");
    let g = get(&server, "steam:2").await;
    assert!(g.save_locations.is_empty());
    assert_eq!(g.name, "Celeste", "P5 : rien n'est gardé");

    let unknown_fields = json!({ "add_save_locations": [
        { "pattern": "<winAppData>/Jeu/k", "kind": "save", "source": "user", "confirmed": true, "futur": 1 }], "autre": 2 });
    assert_eq!(
        patch(&server, &pc, "steam:2", unknown_fields).await.status(),
        StatusCode::OK,
        "P6"
    );
    let response = patch(&server, &pc, "steam:2", json!({ "remove_save_locations": [42] })).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST, "P7");

    let dir = server.stop().await;
    let db = dir.path().join("data/savesync.sqlite");
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "INSERT INTO game_locations SELECT id, '<home>/.ssh/id_rsa', 'save', 'user', 1, NULL, 1 FROM games WHERE key = 'steam:1';
             INSERT INTO game_locations SELECT id, '<home>/**', 'save', 'user', 1, NULL, 1 FROM games WHERE key = 'steam:1';",
        )
        .unwrap();
        for n in 0..40 {
            conn.execute(
                "INSERT INTO game_locations SELECT id, ?1, 'mirror', 'user', 1, NULL, 1 FROM games WHERE key = 'steam:2'",
                [format!("<winAppData>/Futur/m{n}")],
            )
            .unwrap();
        }
    }
    let server = TestServer::start_in(dir, |_| {}).await;
    let g = get(&server, "steam:1").await;
    assert!(
        !g.save_locations
            .iter()
            .any(|l| l.pattern.as_str().contains(".ssh") || l.pattern.as_str().ends_with("**")),
        "P8 : une ligne refusée déjà en base n'est jamais servie"
    );
    let raw = stored(&server, "steam:1").await;
    let hidden: Vec<(&str, &str)> = raw
        .iter()
        .filter_map(|l| Some((l["pattern"].as_str()?, l["hidden"].as_str()?)))
        .collect();
    assert_eq!(hidden, [("<home>/**", "invalid"), ("<home>/.ssh/id_rsa", "sensitive")]);
    let response = server
        .admin(Method::PATCH, "/api/v1/games/steam:1")
        .header("x-savesync-admin", "1")
        .json(&json!({ "remove_save_locations": ["<home>/**", "<home>/.ssh/id_rsa"] }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "B4 : un motif invalide se retire");
    assert_eq!(stored(&server, "steam:1").await.len(), 4);

    let g = get(&server, "steam:2").await;
    assert_eq!(
        patterns(&g),
        ["<winAppData>/Jeu/k"],
        "P9 : types inconnus invisibles aux appareils"
    );
    assert_eq!(
        stored(&server, "steam:2").await.len(),
        41,
        "mais visibles dans l'interface web"
    );
    let response = patch(
        &server,
        &pc,
        "steam:2",
        json!({ "add_save_locations": [loc("<winAppData>/Jeu/new", "save", true)] }),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "P9 : les lignes cachées ne comptent pas dans la limite"
    );
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn revoked_device_confirmations_are_withdrawn() {
    let server = TestServer::start().await;
    let pc = server.pair("PC").await;
    let deck = server.pair("Deck").await;
    let lost = server.pair("Perdu").await;
    game(&server, &pc, "steam:1", b"un").await;
    let only_lost = "<winAppData>/Jeu/seul.sav";
    let shared = "<winAppData>/Jeu/commun.sav";
    let body = json!({ "add_save_locations": [loc(only_lost, "save", true), loc(shared, "save", true)] });
    assert_eq!(patch(&server, &lost, "steam:1", body).await.status(), StatusCode::OK);
    assert_eq!(
        patch(
            &server,
            &deck,
            "steam:1",
            json!({ "add_save_locations": [loc(shared, "save", true)] })
        )
        .await
        .status(),
        StatusCode::OK
    );
    let unconfirmed = "<winAppData>/Jeu/propose.sav";
    assert_eq!(
        patch(
            &server,
            &pc,
            "steam:1",
            json!({ "add_save_locations": [loc(unconfirmed, "save", false)] })
        )
        .await
        .status(),
        StatusCode::OK
    );

    let changed = "<winAppData>/Jeu/modifie.sav";
    let proposal = json!({ "add_save_locations": [loc(changed, "save", false)] });
    assert_eq!(patch(&server, &pc, "steam:1", proposal).await.status(), StatusCode::OK);
    let takeover = json!({ "add_save_locations": [loc(changed, "ignore", true)] });
    let g: GameSummary = patch(&server, &lost, "steam:1", takeover).await.json().await.unwrap();
    assert!(
        g.save_locations
            .iter()
            .any(|l| l.pattern.as_str() == changed && l.kind == SaveLocationKind::Ignore)
    );

    let devices: Value = server
        .admin(Method::GET, "/api/v1/devices")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = devices["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "Perdu")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let response = server
        .admin(Method::DELETE, &format!("/api/v1/devices/{id}"))
        .header("x-savesync-admin", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    let g = get(&server, "steam:1").await;
    let state: Vec<(&str, bool, SaveLocationKind)> = g
        .save_locations
        .iter()
        .map(|l| (l.pattern.as_str(), l.confirmed, l.kind))
        .collect();
    assert_eq!(
        state,
        [
            (shared, true, SaveLocationKind::Save),
            (changed, false, SaveLocationKind::Save),
            (unconfirmed, false, SaveLocationKind::Save),
            (only_lost, false, SaveLocationKind::Save)
        ],
        "seul ce que l'appareil retiré était seul à confirmer redevient à confirmer"
    );
    assert_eq!(
        patch(
            &server,
            &pc,
            "steam:1",
            json!({ "add_save_locations": [loc(only_lost, "save", true)] })
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert!(
        get(&server, "steam:1")
            .await
            .save_locations
            .iter()
            .all(|l| l.confirmed || l.pattern.as_str() == unconfirmed || l.pattern.as_str() == changed)
    );
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn admin_location_route() {
    let server = TestServer::start().await;
    let pc = server.pair("PC").await;
    game(&server, &pc, "steam:1", b"un").await;
    let path = "/admin/api/games/steam:1/locations";
    let response = server.device(&pc, Method::GET, path).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN, "R1");
    let response = server.client.get(server.url(path)).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "R2");
    let response = server
        .admin(Method::GET, "/admin/api/games/steam:404/locations")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND, "R3");
    let response = server
        .admin(Method::GET, "/admin/api/games/..%2F..%2Fx/locations")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST, "R4");
    let dir = server.stop().await;
    {
        let conn = rusqlite::Connection::open(dir.path().join("data/savesync.sqlite")).unwrap();
        conn.execute(
            "INSERT INTO game_locations SELECT id, '<img src=x onerror=alert(1)>', '\"><script>', 'user', 1, \
             '</code><b>', 1 FROM games WHERE key = 'steam:1'",
            [],
        )
        .unwrap();
    }
    let server = TestServer::start_in(dir, |_| {}).await;
    let response = server.admin(Method::GET, path).send().await.unwrap();
    assert_eq!(response.headers()["content-type"], "application/json", "R5");
    assert_eq!(stored(&server, "steam:1").await[0]["hidden"], "invalid");
    let served = server
        .admin(Method::GET, "/api/v1/games/steam:1")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!served.contains("onerror"), "R6");
    let removal = json!({ "remove_save_locations": ["<img src=x onerror=alert(1)>"] });
    assert_eq!(
        patch(&server, &pc, "steam:1", removal).await.status(),
        StatusCode::OK,
        "R7"
    );
    assert!(stored(&server, "steam:1").await.is_empty());
    server.stop().await;
}
