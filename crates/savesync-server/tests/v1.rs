mod common;

use std::io::{Read, Write};
use std::time::Duration;

use common::{ADMIN_KEY, TestServer, entry};
use reqwest::{Method, StatusCode, header};
use savesync_core::api::{CreateSnapshotResponse, GameList, GameSummary, ServerEvent, SnapshotList, SnapshotSummary};
use savesync_core::diff::{ChangeKind, SnapshotDiff};
use savesync_core::snapshot::{Entry, SnapshotReason};
use savesync_core::{Sha256, SnapshotId, UnixMillis};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn save(
    server: &TestServer,
    token: &str,
    key: &str,
    parent: Option<SnapshotId>,
    reason: SnapshotReason,
    files: &[(&str, &[u8])],
) -> CreateSnapshotResponse {
    let contents: Vec<&[u8]> = files.iter().map(|(_, c)| *c).collect();
    server.upload(token, &contents).await;
    let entries: Vec<Entry> = files.iter().map(|(p, c)| entry(p, c)).collect();
    let response = server.commit(token, key, parent, reason, entries).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    response.json().await.unwrap()
}

async fn json_of(response: reqwest::Response) -> Value {
    let status = response.status();
    let text = response.text().await.unwrap();
    assert!(status.is_success(), "{status} {text}");
    serde_json::from_str(&text).unwrap_or(Value::Null)
}

async fn snapshots(server: &TestServer, key: &str) -> Vec<SnapshotSummary> {
    let list: SnapshotList = server
        .admin(Method::GET, &format!("/api/v1/games/{key}/snapshots"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    list.snapshots
}

async fn games(server: &TestServer) -> Vec<GameSummary> {
    let list: GameList = server
        .admin(Method::GET, "/api/v1/games")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    list.games
}

async fn audit_actions(server: &TestServer) -> Vec<String> {
    let audit = json_of(server.admin(Method::GET, "/admin/api/audit").send().await.unwrap()).await;
    audit["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["action"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn devices_can_only_add() {
    let server = TestServer::start().await;
    let pc = server.pair("PC").await;
    let deck = server.pair("Deck").await;
    let key = "steam:620";
    let v1 = save(&server, &pc, key, None, SnapshotReason::Auto, &[("<home>/a", b"1")]).await;
    let v2 = save(
        &server,
        &pc,
        key,
        Some(v1.head),
        SnapshotReason::Auto,
        &[("<home>/a", b"2")],
    )
    .await;
    let pin = |token: &str, id: SnapshotId, pinned: bool| {
        server
            .device(token, Method::PATCH, &format!("/api/v1/games/{key}/snapshots/{id}"))
            .json(&json!({ "pinned": pinned, "label": "avant le boss" }))
            .send()
    };
    assert_eq!(pin(&pc, v1.head, true).await.unwrap().status(), StatusCode::OK);
    assert_eq!(
        pin(&deck, v1.head, false).await.unwrap().status(),
        StatusCode::FORBIDDEN,
        "épinglée par un autre appareil"
    );
    assert_eq!(pin(&deck, v2.head, true).await.unwrap().status(), StatusCode::OK);
    assert_eq!(pin(&deck, v2.head, false).await.unwrap().status(), StatusCode::OK);
    assert_eq!(pin(&pc, v1.head, false).await.unwrap().status(), StatusCode::OK);
    assert_eq!(pin(&deck, v1.head, true).await.unwrap().status(), StatusCode::OK);
    let unpinned = server
        .admin(Method::PATCH, &format!("/api/v1/games/{key}/snapshots/{}", v1.head))
        .json(&json!({ "pinned": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        unpinned.status(),
        StatusCode::OK,
        "l'administration peut tout désépingler"
    );

    let patch = |token: &str, body: Value| {
        server
            .device(token, Method::PATCH, &format!("/api/v1/games/{key}"))
            .json(&body)
            .send()
    };
    assert_eq!(
        patch(&pc, json!({ "aliases": ["nonsteam:portal-2"], "name": "Portal 2" }))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        patch(&deck, json!({ "aliases": [] })).await.unwrap().status(),
        StatusCode::FORBIDDEN,
        "retirer un alias"
    );
    assert_eq!(
        patch(&deck, json!({ "aliases": ["nonsteam:portal-2", "gog:1"] }))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        patch(&deck, json!({ "keep_last": 50 })).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        patch(&deck, json!({ "needs_review": false })).await.unwrap().status(),
        StatusCode::OK
    );

    let devices: Value = json_of(server.device(&pc, Method::GET, "/api/v1/devices").send().await.unwrap()).await;
    let deck_id = devices["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "Deck")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let revoke = server
        .device(&pc, Method::DELETE, &format!("/api/v1/devices/{deck_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        revoke.status(),
        StatusCode::FORBIDDEN,
        "un appareil n'en retire pas un autre"
    );
    for (path, method) in [
        (format!("/admin/api/games/{key}"), Method::DELETE),
        (format!("/admin/api/games/{key}/snapshots/{}", v1.head), Method::DELETE),
        ("/admin/api/trash".to_owned(), Method::GET),
        ("/admin/api/audit".to_owned(), Method::GET),
        ("/admin/api/notifications".to_owned(), Method::GET),
        ("/admin/api/export/archive.zip".to_owned(), Method::GET),
    ] {
        let response = server.device(&pc, method, &path).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
    }
    let itself = server
        .device(&deck, Method::DELETE, &format!("/api/v1/devices/{deck_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        itself.status(),
        StatusCode::NO_CONTENT,
        "un appareil peut se retirer lui-même"
    );
    let actions = audit_actions(&server).await;
    for expected in [
        "pairing_approved",
        "snapshot_unpinned",
        "game_renamed",
        "device_revoked",
    ] {
        assert!(
            actions.iter().any(|a| a == expected),
            "{expected} absent de {actions:?}"
        );
    }
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn trash_keeps_everything_for_30_days() {
    let server = TestServer::start().await;
    let pc = server.pair("PC").await;
    let key = "nonsteam:celeste";
    let v1 = save(&server, &pc, key, None, SnapshotReason::Auto, &[("<home>/s", b"v1")]).await;
    let v2 = save(
        &server,
        &pc,
        key,
        Some(v1.head),
        SnapshotReason::Auto,
        &[("<home>/s", b"v2")],
    )
    .await;

    let head = server
        .admin(Method::DELETE, &format!("/admin/api/games/{key}/snapshots/{}", v2.head))
        .send()
        .await
        .unwrap();
    assert_eq!(head.status(), StatusCode::BAD_REQUEST, "la version actuelle reste");
    let deleted = server
        .admin(Method::DELETE, &format!("/admin/api/games/{key}/snapshots/{}", v1.head))
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    assert_eq!(snapshots(&server, key).await.len(), 1);
    let trash = json_of(server.admin(Method::GET, "/admin/api/trash").send().await.unwrap()).await;
    assert_eq!(trash["days"], 30);
    assert_eq!(trash["snapshots"][0]["seq"], 1);
    assert_eq!(trash["snapshots"][0]["game_name"], "Celeste");
    let gc = json_of(server.admin(Method::POST, "/admin/api/gc").send().await.unwrap()).await;
    assert_eq!(
        gc["deleted_blobs"], 0,
        "les fichiers d'une version à la corbeille restent"
    );

    let restored = server
        .admin(Method::POST, &format!("/admin/api/trash/snapshots/{}/restore", v1.head))
        .send()
        .await
        .unwrap();
    assert_eq!(restored.status(), StatusCode::NO_CONTENT);
    let list = snapshots(&server, key).await;
    assert_eq!(list.len(), 2);
    assert!(list[1].pinned, "restaurée et épinglée pour échapper à la rétention");

    let gone = server
        .admin(Method::DELETE, &format!("/admin/api/games/{key}"))
        .send()
        .await
        .unwrap();
    assert_eq!(gone.status(), StatusCode::NO_CONTENT);
    assert!(games(&server).await.is_empty());
    let missing = server
        .device(&pc, Method::GET, &format!("/api/v1/games/{key}"))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    let fresh = save(&server, &pc, key, None, SnapshotReason::Auto, &[("<home>/s", b"v3")]).await;
    assert_eq!(
        fresh.snapshot.seq, 1,
        "un appareil qui renvoie la clé crée un nouveau jeu"
    );
    let trash = json_of(server.admin(Method::GET, "/admin/api/trash").send().await.unwrap()).await;
    let trashed_id = trash["games"][0]["id"].as_i64().unwrap();
    assert_eq!(trash["games"][0]["key"], key);
    assert_eq!(trash["games"][0]["snapshot_count"], 2);
    let back = json_of(
        server
            .admin(Method::POST, &format!("/admin/api/trash/games/{trashed_id}/restore"))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(back["merged"], true);
    let list = snapshots(&server, key).await;
    assert_eq!(list.iter().map(|s| s.seq).collect::<Vec<_>>(), vec![3, 2, 1]);
    assert_eq!(
        list[0].id, fresh.head,
        "la version la plus récente reste la version actuelle"
    );
    let game: GameSummary = server
        .admin(Method::GET, &format!("/api/v1/games/{key}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(game.head.unwrap().id, fresh.head);

    let doomed = save(
        &server,
        &pc,
        "steam:70",
        None,
        SnapshotReason::Auto,
        &[("<home>/x", b"jeu jetable")],
    )
    .await;
    server
        .admin(Method::DELETE, "/admin/api/games/steam:70")
        .send()
        .await
        .unwrap();
    let trash = json_of(server.admin(Method::GET, "/admin/api/trash").send().await.unwrap()).await;
    let id = trash["games"][0]["id"].as_i64().unwrap();
    let purge = server
        .admin(Method::DELETE, &format!("/admin/api/trash/games/{id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(purge.status(), StatusCode::NO_CONTENT);
    let gc = json_of(server.admin(Method::POST, "/admin/api/gc").send().await.unwrap()).await;
    assert_eq!(
        gc["deleted_blobs"], 2,
        "contenu et manifeste du jeu supprimé définitivement"
    );
    let blob = server
        .device(
            &pc,
            Method::GET,
            &format!("/api/v1/blobs/{}", doomed.snapshot.manifest_sha256),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(blob.status(), StatusCode::NOT_FOUND);

    let state = server.server.as_ref().unwrap().state.clone();
    server
        .admin(
            Method::DELETE,
            &format!("/admin/api/games/{key}/snapshots/{}", list[2].id),
        )
        .send()
        .await
        .unwrap();
    let in_29_days = UnixMillis(UnixMillis::now().0 + 29 * 86_400_000);
    let kept = savesync_server::maintenance::expire_trash(&state, in_29_days)
        .await
        .unwrap();
    assert_eq!(kept, Default::default());
    let in_31_days = UnixMillis(UnixMillis::now().0 + 31 * 86_400_000);
    let expired = savesync_server::maintenance::expire_trash(&state, in_31_days)
        .await
        .unwrap();
    assert_eq!((expired.games, expired.snapshots), (0, 1));
    let actions = audit_actions(&server).await;
    for expected in [
        "snapshot_trashed",
        "snapshot_restored",
        "game_trashed",
        "game_restored",
        "trash_purged",
        "trash_expired",
    ] {
        assert!(
            actions.iter().any(|a| a == expected),
            "{expected} absent de {actions:?}"
        );
    }
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn merge_two_names_of_the_same_game() {
    let server = TestServer::start().await;
    let pc = server.pair("PC").await;
    let deck = server.pair("Deck").await;
    let a1 = save(
        &server,
        &pc,
        "nonsteam:celeste",
        None,
        SnapshotReason::Auto,
        &[("<home>/s", b"pc 1")],
    )
    .await;
    let b1 = save(
        &server,
        &deck,
        "nonsteam:celeste-deck",
        None,
        SnapshotReason::Auto,
        &[("<home>/s", b"deck 1")],
    )
    .await;
    let a2 = save(
        &server,
        &pc,
        "nonsteam:celeste",
        Some(a1.head),
        SnapshotReason::Auto,
        &[("<home>/s", b"pc 2")],
    )
    .await;
    let merged = json_of(
        server
            .admin(Method::POST, "/admin/api/games/nonsteam:celeste-deck/merge")
            .json(&json!({ "into": "nonsteam:celeste" }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(merged["key"], "nonsteam:celeste");
    assert_eq!(merged["aliases"], json!(["nonsteam:celeste-deck"]));
    assert_eq!(merged["snapshot_count"], 3);
    assert_eq!(merged["head"]["id"], a2.head.to_string());
    let list = snapshots(&server, "nonsteam:celeste-deck").await;
    let order: Vec<(u64, SnapshotId)> = list.iter().map(|s| (s.seq, s.id)).collect();
    assert_eq!(
        order,
        vec![(3, a2.head), (2, b1.head), (1, a1.head)],
        "entrelacées par date"
    );
    assert_eq!(games(&server).await.len(), 1);
    let detail = server
        .device(
            &deck,
            Method::GET,
            &format!("/api/v1/games/nonsteam:celeste/snapshots/{}", b1.head),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(detail.status(), StatusCode::OK, "le manifeste d'origine reste lisible");
    let conflict = server
        .commit(
            &deck,
            "nonsteam:celeste-deck",
            Some(b1.head),
            SnapshotReason::Auto,
            vec![entry("<home>/s", b"pc 1")],
        )
        .await;
    assert_eq!(
        conflict.status(),
        StatusCode::CONFLICT,
        "l'autre appareil retombe sur un conflit, rien n'est écrasé"
    );
    let gc = json_of(server.admin(Method::POST, "/admin/api/gc").send().await.unwrap()).await;
    assert_eq!(gc["deleted_blobs"], 0);
    let itself = server
        .admin(Method::POST, "/admin/api/games/nonsteam:celeste/merge")
        .json(&json!({ "into": "nonsteam:celeste-deck" }))
        .send()
        .await
        .unwrap();
    assert_eq!(itself.status(), StatusCode::BAD_REQUEST);
    server.stop().await;
}

async fn set_retention(server: &TestServer, settings: Value) {
    json_of(
        server
            .admin(Method::PUT, "/admin/api/settings")
            .json(&settings)
            .send()
            .await
            .unwrap(),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn merging_keeps_the_other_current_version() {
    let server = TestServer::start().await;
    let pc = server.pair("PC").await;
    let deck = server.pair("Deck").await;
    let a1 = save(
        &server,
        &pc,
        "nonsteam:celeste",
        None,
        SnapshotReason::Auto,
        &[("<home>/s", b"pc 1")],
    )
    .await;
    let b1 = save(
        &server,
        &deck,
        "nonsteam:celeste-deck",
        None,
        SnapshotReason::Auto,
        &[("<home>/s", b"deck 1")],
    )
    .await;
    let a2 = save(
        &server,
        &pc,
        "nonsteam:celeste",
        Some(a1.head),
        SnapshotReason::Auto,
        &[("<home>/s", b"pc 2")],
    )
    .await;
    set_retention(
        &server,
        json!({ "default_keep_last": 1, "keep_daily": 0, "keep_weekly": 0 }),
    )
    .await;
    json_of(
        server
            .admin(Method::POST, "/admin/api/games/nonsteam:celeste-deck/merge")
            .json(&json!({ "into": "nonsteam:celeste" }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    save(
        &server,
        &pc,
        "nonsteam:celeste",
        Some(a2.head),
        SnapshotReason::Auto,
        &[("<home>/s", b"pc 3")],
    )
    .await;
    let list = snapshots(&server, "nonsteam:celeste").await;
    let deck_head = list
        .iter()
        .find(|s| s.id == b1.head)
        .expect("version actuelle du Deck perdue après la fusion");
    assert!(deck_head.pinned);
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_flood_of_versions_cannot_erase_the_day() {
    let server = TestServer::start().await;
    let pc = server.pair("PC").await;
    let key = "steam:620";
    // Sans paliers par jour ni par semaine : un passage de minuit UTC pendant le test ne change rien.
    set_retention(
        &server,
        json!({ "default_keep_last": 3, "keep_daily": 0, "keep_weekly": 0 }),
    )
    .await;
    let good = save(
        &server,
        &pc,
        key,
        None,
        SnapshotReason::Auto,
        &[("<home>/s", b"bonne partie")],
    )
    .await;
    let mut parent = good.head;
    for i in 0..3 {
        let content = format!("chiffré par le rançongiciel {i}");
        parent = save(
            &server,
            &pc,
            key,
            Some(parent),
            SnapshotReason::Auto,
            &[("<home>/s", content.as_bytes())],
        )
        .await
        .head;
    }
    let list = snapshots(&server, key).await;
    assert_eq!(list.len(), 3);
    assert!(list.iter().all(|s| s.id != good.head));
    let trash = json_of(server.admin(Method::GET, "/admin/api/trash").send().await.unwrap()).await;
    assert_eq!(
        trash["snapshots"][0]["id"],
        good.head.to_string(),
        "écartée par la rafale, mais gardée à la corbeille"
    );
    let restored = server
        .admin(
            Method::POST,
            &format!("/admin/api/trash/snapshots/{}/restore", good.head),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(restored.status(), StatusCode::NO_CONTENT);
    assert!(
        snapshots(&server, key)
            .await
            .iter()
            .any(|s| s.id == good.head && s.pinned)
    );

    server
        .admin(Method::PATCH, &format!("/api/v1/games/{key}/snapshots/{}", good.head))
        .json(&json!({ "pinned": false }))
        .send()
        .await
        .unwrap();
    let state = server.server.as_ref().unwrap().state.clone();
    let in_two_days = UnixMillis(UnixMillis::now().0 + 2 * 86_400_000);
    let deleted = state
        .db
        .call(move |conn| Ok(savesync_server::retention::apply_all(conn, in_two_days)?))
        .await
        .unwrap();
    assert_eq!(deleted, 1);
    let trash = json_of(server.admin(Method::GET, "/admin/api/trash").send().await.unwrap()).await;
    assert!(
        trash["snapshots"].as_array().unwrap().is_empty(),
        "plus d'un jour : la rétention ordinaire supprime directement"
    );
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn set_aside_files_are_kept_a_year_whatever_the_policy() {
    let server = TestServer::start().await;
    let pc = server.pair("PC").await;
    let deck = server.pair("Deck").await;
    let key = "steam:940230";
    // Sans paliers par jour ni par semaine : un passage de minuit UTC pendant le test ne change rien.
    set_retention(
        &server,
        json!({ "default_keep_last": 20, "keep_daily": 0, "keep_weekly": 0 }),
    )
    .await;
    let head = save(&server, &pc, key, None, SnapshotReason::Auto, &[("<home>/s", b"pc 1")]).await;
    let set_aside = save(
        &server,
        &deck,
        key,
        None,
        SnapshotReason::PreRestore,
        &[("<home>/s", b"15 h hors ligne")],
    )
    .await;
    assert_eq!(set_aside.head, head.head, "la tête ne bouge pas");
    let mut parent = head.head;
    for i in 0..25 {
        let content = format!("partie {i}");
        parent = save(
            &server,
            &deck,
            key,
            Some(parent),
            SnapshotReason::Auto,
            &[("<home>/s", content.as_bytes())],
        )
        .await
        .head;
    }
    let survives = |list: &[SnapshotSummary]| list.iter().any(|s| s.id == set_aside.snapshot.id);
    let list = snapshots(&server, key).await;
    assert!(survives(&list), "mise de côté écartée par la rafale de parties");
    assert!(
        list.iter().all(|s| s.id != head.head),
        "la règle ordinaire s'applique au reste"
    );

    let state = server.server.as_ref().unwrap().state.clone();
    let apply_at = |days: i64| {
        let state = state.clone();
        async move {
            let at = UnixMillis(UnixMillis::now().0 + days * 86_400_000);
            state
                .db
                .call(move |conn| Ok(savesync_server::retention::apply_all(conn, at)?))
                .await
                .unwrap()
        }
    };
    apply_at(364).await;
    assert!(survives(&snapshots(&server, key).await));
    json_of(server.admin(Method::POST, "/admin/api/gc").send().await.unwrap()).await;
    let missing = json_of(
        server
            .device(&pc, Method::POST, "/api/v1/blobs/missing")
            .json(&json!({ "blobs": [Sha256::digest(b"15 h hors ligne")] }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        missing["missing"],
        json!([]),
        "contenu mis de côté épargné par le ménage"
    );

    assert_eq!(apply_at(366).await, 1);
    assert!(!survives(&snapshots(&server, key).await));
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn differences_between_versions() {
    let server = TestServer::start().await;
    let pc = server.pair("PC").await;
    let key = "steam:620";
    let v1 = save(
        &server,
        &pc,
        key,
        None,
        SnapshotReason::Auto,
        &[
            ("<home>/keep", b"same"),
            ("<home>/old", b"gone"),
            ("<home>/slot", b"short"),
        ],
    )
    .await;
    let v2 = save(
        &server,
        &pc,
        key,
        Some(v1.head),
        SnapshotReason::Auto,
        &[
            ("<home>/keep", b"same"),
            ("<home>/new", b"fresh"),
            ("<home>/slot", b"much longer"),
        ],
    )
    .await;
    let diff: SnapshotDiff = server
        .device(
            &pc,
            Method::GET,
            &format!("/api/v1/games/{key}/snapshots/{}/diff", v2.head),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(diff.base, Some(v1.head), "par défaut : la version précédente");
    assert_eq!(diff.unchanged, 1);
    let kinds: Vec<(&str, ChangeKind)> = diff.changes.iter().map(|c| (c.path.as_str(), c.kind)).collect();
    assert_eq!(
        kinds,
        vec![
            ("<home>/new", ChangeKind::Added),
            ("<home>/old", ChangeKind::Removed),
            ("<home>/slot", ChangeKind::Modified),
        ]
    );
    assert_eq!(diff.changes[2].after.as_ref().unwrap().size, 11);
    let reverse: SnapshotDiff = server
        .device(
            &pc,
            Method::GET,
            &format!("/api/v1/games/{key}/snapshots/{}/diff?base={}", v1.head, v2.head),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reverse.changes[0].kind, ChangeKind::Removed);
    let first: SnapshotDiff = server
        .device(
            &pc,
            Method::GET,
            &format!("/api/v1/games/{key}/snapshots/{}/diff", v1.head),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!((first.base, first.changes.len()), (None, 3));
    server.stop().await;
}

async fn next_event(response: &mut reqwest::Response, buffer: &mut String) -> Option<(String, ServerEvent)> {
    loop {
        if let Some(end) = buffer.find("\n\n") {
            let block: String = buffer.drain(..end + 2).collect();
            let mut name = None;
            let mut data = String::new();
            for line in block.lines() {
                if let Some(value) = line.strip_prefix("event:") {
                    name = Some(value.trim().to_owned());
                } else if let Some(value) = line.strip_prefix("data:") {
                    data.push_str(value.trim());
                }
            }
            if let Some(name) = name {
                return Some((name, serde_json::from_str(&data).unwrap()));
            }
            continue;
        }
        let chunk = tokio::time::timeout(Duration::from_secs(10), response.chunk())
            .await
            .expect("événement attendu")
            .ok()??;
        buffer.push_str(&String::from_utf8_lossy(&chunk));
    }
}

fn files_state(dir: &std::path::Path) -> Vec<(std::path::PathBuf, u64, std::time::SystemTime)> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_owned()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let meta = entry.metadata().unwrap();
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                found.push((entry.path(), meta.len(), meta.modified().unwrap()));
            }
        }
    }
    found.sort();
    found
}

#[tokio::test(flavor = "multi_thread")]
async fn events_are_pushed_and_idle_streams_write_nothing() {
    let server = TestServer::start().await;
    let pc = server.pair("PC").await;
    let deck = server.pair("Deck").await;
    let unauthenticated = server.client.get(server.url("/api/v1/events")).send().await.unwrap();
    assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);
    let mut stream = server
        .device(&deck, Method::GET, "/api/v1/events")
        .timeout(Duration::from_secs(600))
        .send()
        .await
        .unwrap();
    assert_eq!(stream.status(), StatusCode::OK);
    assert!(
        stream.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    let mut buffer = String::new();

    let state = server.server.as_ref().unwrap().state.clone();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let before = state.db.call_blocking(|conn| conn.total_changes());
    let files_before = files_state(&server.data());
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(state.db.call_blocking(|conn| conn.total_changes()), before);
    assert_eq!(
        files_state(&server.data()),
        files_before,
        "connexion ouverte : rien d'écrit"
    );
    assert_eq!(state.events.clients(), 1);

    let v1 = save(
        &server,
        &pc,
        "steam:620",
        None,
        SnapshotReason::Auto,
        &[("<home>/a", b"pc")],
    )
    .await;
    let (name, event) = next_event(&mut stream, &mut buffer).await.unwrap();
    assert_eq!(name, "snapshot_created");
    assert!(matches!(event, ServerEvent::SnapshotCreated { snapshot } if snapshot.id == v1.head));
    let (_, event) = next_event(&mut stream, &mut buffer).await.unwrap();
    assert_eq!(
        event,
        ServerEvent::HeadChanged {
            game: "steam:620".parse().unwrap(),
            head: Some(v1.head)
        }
    );

    save(
        &server,
        &deck,
        "steam:620",
        None,
        SnapshotReason::Conflict,
        &[("<home>/a", b"deck")],
    )
    .await;
    let mut names = Vec::new();
    for _ in 0..3 {
        names.push(next_event(&mut stream, &mut buffer).await.unwrap().0);
    }
    assert_eq!(names, vec!["snapshot_created", "head_changed", "needs_review"]);

    let nonce = savesync_core::pairing::PairingNonce::generate().unwrap();
    let pair: savesync_core::api::PairResponse = server
        .client
        .post(server.url("/api/v1/pair"))
        .json(&savesync_core::api::PairRequest {
            device_name: "Portable".into(),
            platform: savesync_core::api::Platform::Windows,
            app_version: "0.2.0".into(),
            nonce_commitment: nonce.commitment(),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    server
        .client
        .post(server.url(&format!("/api/v1/pair/{}/confirm", pair.request_id)))
        .json(&json!({ "client_nonce": nonce }))
        .send()
        .await
        .unwrap();
    let (name, event) = next_event(&mut stream, &mut buffer).await.unwrap();
    assert_eq!(name, "pairing_requested");
    assert!(matches!(event, ServerEvent::PairingRequested { request } if request.device_name == "Portable"));

    server
        .admin(Method::DELETE, "/admin/api/games/steam:620")
        .send()
        .await
        .unwrap();
    assert_eq!(
        next_event(&mut stream, &mut buffer).await.unwrap().1,
        ServerEvent::GamesChanged
    );

    let stopped = tokio::time::timeout(Duration::from_secs(10), server.stop()).await;
    assert!(stopped.is_ok(), "un flux ouvert ne bloque pas l'arrêt du serveur");
    let ended = tokio::time::timeout(Duration::from_secs(5), async {
        while let Ok(Some(_)) = stream.chunk().await {}
    })
    .await;
    assert!(ended.is_ok(), "le flux se termine à l'arrêt");
}

#[tokio::test(flavor = "multi_thread")]
async fn maintenance_with_nothing_to_do_writes_nothing() {
    let server = TestServer::start().await;
    let pc = server.pair("PC").await;
    save(
        &server,
        &pc,
        "steam:620",
        None,
        SnapshotReason::Auto,
        &[("<home>/a", b"x")],
    )
    .await;
    json_of(
        server
            .admin(Method::PUT, "/admin/api/notifications")
            .json(&json!({ "ntfy": { "url": "http://127.0.0.1:9/sujet" } }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    let state = server.server.as_ref().unwrap().state.clone();
    let pass = || async {
        let now = UnixMillis::now();
        let retained = state
            .db
            .call(move |conn| Ok(savesync_server::retention::apply_all(conn, now)?))
            .await
            .unwrap();
        assert_eq!(retained, 0);
        savesync_server::maintenance::expire_trash(&state, now).await.unwrap();
        assert_eq!(
            savesync_server::maintenance::check_silent_devices(&state, now)
                .await
                .unwrap(),
            0
        );
        savesync_server::maintenance::collect_garbage(&state).await.unwrap();
    };
    // Le premier lecteur après une écriture pose sa marque dans le -shm de SQLite : une fois, pas à chaque passage.
    pass().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let before = state.db.call_blocking(|conn| conn.total_changes());
    let files_before = files_state(&server.data());
    for _ in 0..3 {
        pass().await;
    }
    assert_eq!(state.db.call_blocking(|conn| conn.total_changes()), before);
    assert_eq!(files_state(&server.data()), files_before, "ménage sans rien à faire");
    server.stop().await;
}

async fn ends_soon(stream: &mut reqwest::Response) -> bool {
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Ok(Some(_)) = stream.chunk().await {}
    })
    .await
    .is_ok()
}

#[tokio::test(flavor = "multi_thread")]
async fn revoked_access_closes_open_event_streams() {
    let server = TestServer::start().await;
    let pc = server.pair("PC").await;
    let deck = server.pair("Deck").await;
    let open = |request: reqwest::RequestBuilder| async move {
        let response = request.timeout(Duration::from_secs(600)).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response
    };
    let mut deck_stream = open(server.device(&deck, Method::GET, "/api/v1/events")).await;
    let mut pc_stream = open(server.device(&pc, Method::GET, "/api/v1/events")).await;
    let devices = json_of(server.admin(Method::GET, "/api/v1/devices").send().await.unwrap()).await;
    let deck_id = devices["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "Deck")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let revoked = server
        .admin(Method::DELETE, &format!("/api/v1/devices/{deck_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
    assert!(ends_soon(&mut deck_stream).await, "flux de l'appareil retiré fermé");
    let refused = server
        .device(&deck, Method::GET, "/api/v1/events")
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);

    let v1 = save(
        &server,
        &pc,
        "steam:620",
        None,
        SnapshotReason::Auto,
        &[("<home>/a", b"pc")],
    )
    .await;
    let mut buffer = String::new();
    let (_, mut event) = next_event(&mut pc_stream, &mut buffer).await.unwrap();
    if event == ServerEvent::DevicesChanged {
        event = next_event(&mut pc_stream, &mut buffer).await.unwrap().1;
    }
    assert!(
        matches!(event, ServerEvent::SnapshotCreated { snapshot } if snapshot.id == v1.head),
        "les autres flux restent ouverts"
    );

    let login = server
        .client
        .post(server.url("/admin/login"))
        .json(&json!({ "key": ADMIN_KEY }))
        .send()
        .await
        .unwrap();
    let cookie = login.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let mut admin_stream = open(
        server
            .client
            .get(server.url("/api/v1/events"))
            .header(header::COOKIE, &cookie),
    )
    .await;
    let logout = server
        .client
        .post(server.url("/admin/logout"))
        .header(header::COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(logout.status(), StatusCode::NO_CONTENT);
    assert!(ends_soon(&mut admin_stream).await, "flux de la session fermée");
    let state = server.server.as_ref().unwrap().state.clone();
    for _ in 0..50 {
        if state.events.clients() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(state.events.clients(), 1, "seul le flux du PC reste");
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn tiered_retention_keeps_both_sides_of_a_conflict() {
    let server = TestServer::start().await;
    let pc = server.pair("PC").await;
    let deck = server.pair("Deck").await;
    let key = "steam:504230";
    let v1 = save(&server, &pc, key, None, SnapshotReason::Auto, &[("<home>/s", b"pc 1")]).await;
    let v2 = save(
        &server,
        &deck,
        key,
        None,
        SnapshotReason::Conflict,
        &[("<home>/s", b"deck 1")],
    )
    .await;
    let v3 = save(
        &server,
        &deck,
        key,
        Some(v2.head),
        SnapshotReason::Auto,
        &[("<home>/s", b"deck 2")],
    )
    .await;
    let updated = json_of(
        server
            .admin(Method::PUT, "/admin/api/settings")
            .json(&json!({ "default_keep_last": 1, "keep_daily": 0, "keep_weekly": 0 }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        updated["retention"],
        json!({ "keep_last": 1, "keep_daily": 0, "keep_weekly": 0 })
    );
    let kept: Vec<SnapshotId> = snapshots(&server, key).await.iter().map(|s| s.id).collect();
    assert_eq!(
        kept,
        vec![v3.head, v2.head, v1.head],
        "« À vérifier » : les deux parties restent"
    );

    server
        .device(&pc, Method::PATCH, &format!("/api/v1/games/{key}"))
        .json(&json!({ "needs_review": false }))
        .send()
        .await
        .unwrap();
    let updated = json_of(
        server
            .admin(Method::PUT, "/admin/api/settings")
            .json(&json!({ "keep_daily": 7 }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(updated["deleted_snapshots"], 2);
    let kept: Vec<SnapshotId> = snapshots(&server, key).await.iter().map(|s| s.id).collect();
    assert_eq!(kept, vec![v3.head]);
    let refused = server
        .admin(Method::PUT, "/admin/api/settings")
        .json(&json!({ "keep_weekly": 100_000 }))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    let status = json_of(server.admin(Method::GET, "/admin/api/status").send().await.unwrap()).await;
    assert_eq!(status["retention"]["keep_daily"], 7);
    assert_eq!(status["retention"]["keep_weekly"], 0);
    assert_eq!(status["integrity"]["schedule"], "weekly");
    assert!(audit_actions(&server).await.iter().any(|a| a == "settings_changed"));
    server.stop().await;
}

struct Captured {
    head: String,
    body: String,
}

async fn fake_receiver(status: &'static str) -> (String, tokio::sync::mpsc::Receiver<Captured>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = tokio::sync::mpsc::channel(8);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut data = Vec::new();
            let mut buffer = [0u8; 4096];
            let (head, body) = loop {
                let read = socket.read(&mut buffer).await.unwrap_or(0);
                if read == 0 {
                    break (String::new(), String::new());
                }
                data.extend_from_slice(&buffer[..read]);
                let text = String::from_utf8_lossy(&data).into_owned();
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let length = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().to_owned())
                        })
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(0);
                    if body.len() >= length {
                        break (head.to_owned(), body.to_owned());
                    }
                }
            };
            let reply = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            let _ = socket.write_all(reply.as_bytes()).await;
            let _ = sender.send(Captured { head, body }).await;
        }
    });
    (address, receiver)
}

#[tokio::test(flavor = "multi_thread")]
async fn notifications_hide_secrets_and_reach_the_services() {
    let server = TestServer::start().await;
    let (ntfy, mut ntfy_calls) = fake_receiver("200 OK").await;
    let (gotify, mut gotify_calls) = fake_receiver("200 OK").await;
    let (discord, mut discord_calls) = fake_receiver("401 Unauthorized").await;
    let view = json_of(
        server
            .admin(Method::PUT, "/admin/api/notifications")
            .json(&json!({
                "ntfy": { "url": format!("{ntfy}/sujet-SECRET"), "token": "tk_SECRET" },
                "gotify": { "url": gotify, "token": "AppSECRET" },
                "discord": { "url": format!("{discord}/api/webhooks/1/SECRET") },
                "device_silent_days": 10,
            }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    let text = view.to_string();
    assert!(!text.contains("SECRET"), "{text}");
    assert_eq!(view["ntfy"]["token_set"], true);
    assert_eq!(view["discord"]["address"], format!("{discord}/…"));
    let again = json_of(
        server
            .admin(Method::GET, "/admin/api/notifications")
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert!(!again.to_string().contains("SECRET"));
    let bad = server
        .admin(Method::PUT, "/admin/api/notifications")
        .json(&json!({ "gotify": { "url": "file:///etc/passwd" } }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    let result = json_of(
        server
            .admin(Method::POST, "/admin/api/notifications/test")
            .send()
            .await
            .unwrap(),
    )
    .await;
    let deliveries = result["deliveries"].as_array().unwrap();
    assert_eq!(deliveries.len(), 3);
    let by_service = |name: &str| deliveries.iter().find(|d| d["service"] == name).unwrap().clone();
    assert_eq!(by_service("ntfy")["ok"], true);
    assert_eq!(by_service("gotify")["ok"], true);
    assert_eq!(by_service("discord")["ok"], false);
    assert_eq!(by_service("discord")["error"], "réponse HTTP 401");
    assert!(!result.to_string().contains("SECRET"));

    let call = ntfy_calls.recv().await.unwrap();
    assert!(call.head.starts_with("POST / "), "{}", call.head);
    assert!(call.head.to_lowercase().contains("authorization: bearer tk_secret"));
    let body: Value = serde_json::from_str(&call.body).unwrap();
    assert_eq!(body["topic"], "sujet-SECRET");
    assert_eq!(body["title"], "SaveSync : notification de test");
    let call = gotify_calls.recv().await.unwrap();
    assert!(call.head.starts_with("POST /message "));
    assert!(call.head.to_lowercase().contains("x-gotify-key: appsecret"));
    let call = discord_calls.recv().await.unwrap();
    assert!(call.head.starts_with("POST /api/webhooks/1/SECRET "));
    let body: Value = serde_json::from_str(&call.body).unwrap();
    assert_eq!(body["embeds"][0]["title"], "SaveSync : notification de test");

    let pc = server.pair("PC").await;
    let deck = server.pair("Deck").await;
    save(
        &server,
        &pc,
        "steam:620",
        None,
        SnapshotReason::Auto,
        &[("<home>/a", b"pc")],
    )
    .await;
    save(
        &server,
        &deck,
        "steam:620",
        None,
        SnapshotReason::Conflict,
        &[("<home>/a", b"deck")],
    )
    .await;
    let call = tokio::time::timeout(Duration::from_secs(10), ntfy_calls.recv())
        .await
        .unwrap()
        .unwrap();
    let body: Value = serde_json::from_str(&call.body).unwrap();
    assert!(body["message"].as_str().unwrap().contains("Deux parties différentes"));
    assert!(body["message"].as_str().unwrap().contains("Deck"));

    let state = server.server.as_ref().unwrap().state.clone();
    let in_11_days = UnixMillis(UnixMillis::now().0 + 11 * 86_400_000);
    let silent = savesync_server::maintenance::check_silent_devices(&state, in_11_days)
        .await
        .unwrap();
    assert_eq!(silent, 2);
    assert_eq!(
        savesync_server::maintenance::check_silent_devices(&state, in_11_days)
            .await
            .unwrap(),
        0,
        "pas deux fois pour le même silence"
    );
    let actions = audit_actions(&server).await;
    assert!(actions.iter().any(|a| a == "notifications_changed"));
    let audit = json_of(server.admin(Method::GET, "/admin/api/audit").send().await.unwrap()).await;
    assert!(!audit.to_string().contains("SECRET"), "aucun secret dans le journal");
    server.stop().await;
}

async fn wait_for_integrity(server: &TestServer) -> Value {
    for _ in 0..100 {
        let status = json_of(server.admin(Method::GET, "/admin/api/integrity").send().await.unwrap()).await;
        if status["running"].is_null() && !status["last"].is_null() {
            return status["last"].clone();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("contrôle d'intégrité trop long");
}

#[tokio::test(flavor = "multi_thread")]
async fn integrity_check_finds_and_heals_damaged_files() {
    let server = TestServer::start().await;
    let pc = server.pair("PC").await;
    let key = "steam:620";
    let good: &[u8] = b"options";
    let damaged: &[u8] = b"partie principale";
    let lost: &[u8] = b"partie secondaire";
    let v1 = save(
        &server,
        &pc,
        key,
        None,
        SnapshotReason::Auto,
        &[("<home>/a", good), ("<home>/b", damaged), ("<home>/c", lost)],
    )
    .await;
    let run = server.admin(Method::POST, "/admin/api/integrity").send().await.unwrap();
    assert_eq!(run.status(), StatusCode::ACCEPTED);
    let report = wait_for_integrity(&server).await;
    assert_eq!(report["checked_blobs"], 4);
    assert_eq!(report["problem_count"], 0);

    let path_of = |content: &[u8]| {
        let hex = Sha256::digest(content).to_hex();
        server.data().join("blobs").join(&hex[0..2]).join(&hex[2..4]).join(hex)
    };
    std::fs::write(
        path_of(damaged),
        zstd::encode_all("rongé par le temps".as_bytes(), 3).unwrap(),
    )
    .unwrap();
    std::fs::remove_file(path_of(lost)).unwrap();
    server.admin(Method::POST, "/admin/api/integrity").send().await.unwrap();
    let report = wait_for_integrity(&server).await;
    assert_eq!(report["problem_count"], 2, "{report}");
    let kinds: Vec<&str> = report["problems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["kind"].as_str().unwrap())
        .collect();
    assert!(kinds.contains(&"damaged") && kinds.contains(&"missing"), "{kinds:?}");
    assert_eq!(report["problems"][0]["affected"][0], "Celeste n° 1");
    assert_eq!(std::fs::read_dir(server.data().join("quarantine")).unwrap().count(), 1);

    let zip = server
        .device(
            &pc,
            Method::GET,
            &format!("/api/v1/games/{key}/snapshots/{}/zip", v1.head),
        )
        .send()
        .await
        .unwrap();
    assert!(zip.bytes().await.is_err(), "archive coupée plutôt qu'un fichier faux");
    let missing: savesync_core::api::MissingBlobsResponse = server
        .device(&pc, Method::POST, "/api/v1/blobs/missing")
        .json(&json!({ "blobs": [Sha256::digest(good), Sha256::digest(damaged), Sha256::digest(lost)] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(missing.missing.len(), 2, "réclamés au prochain envoi");
    save(
        &server,
        &pc,
        key,
        Some(v1.head),
        SnapshotReason::Auto,
        &[("<home>/a", good), ("<home>/b", damaged), ("<home>/c", lost)],
    )
    .await;
    let zip = server
        .device(
            &pc,
            Method::GET,
            &format!("/api/v1/games/{key}/snapshots/{}/zip", v1.head),
        )
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zip)).unwrap();
    let mut content = Vec::new();
    archive.by_name("home/b").unwrap().read_to_end(&mut content).unwrap();
    assert_eq!(content, damaged, "réparé par le renvoi de l'appareil");
    assert!(audit_actions(&server).await.iter().any(|a| a == "integrity_check"));
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn metrics_are_off_by_default_and_protected() {
    let server = TestServer::start().await;
    let response = server.client.get(server.url("/metrics")).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    server.stop().await;

    let token = "jeton-de-supervision-0123";
    let server = TestServer::start_with(|config| config.metrics_token = Some(token.into())).await;
    let pc = server.pair("PC").await;
    save(
        &server,
        &pc,
        "steam:620",
        None,
        SnapshotReason::Auto,
        &[("<home>/a", b"x")],
    )
    .await;
    let anonymous = server.client.get(server.url("/metrics")).send().await.unwrap();
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
    let device = server.device(&pc, Method::GET, "/metrics").send().await.unwrap();
    assert_eq!(device.status(), StatusCode::UNAUTHORIZED);
    for request in [
        server.device(token, Method::GET, "/metrics"),
        server.admin(Method::GET, "/metrics"),
    ] {
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let text = response.text().await.unwrap();
        assert!(text.contains("savesync_games 1"), "{text}");
        assert!(text.contains("savesync_snapshots_created_total 1"));
        assert!(text.contains(&format!("savesync_info{{version=\"{}\"}} 1", env!("CARGO_PKG_VERSION"))));
    }
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn readable_export_and_full_archive_round_trip() {
    let server = TestServer::start().await;
    let pc = server.pair("PC").await;
    let v1 = save(
        &server,
        &pc,
        "steam:504230",
        None,
        SnapshotReason::Auto,
        &[("<winLocalAppData>/Celeste/Saves/0.celeste", b"chapitre 1")],
    )
    .await;
    let v2 = save(
        &server,
        &pc,
        "steam:504230",
        Some(v1.head),
        SnapshotReason::Manual,
        &[
            ("<winLocalAppData>/Celeste/Saves/0.celeste", b"chapitre 2"),
            ("<home>/x", b""),
        ],
    )
    .await;
    server
        .admin(
            Method::PATCH,
            &format!("/api/v1/games/steam:504230/snapshots/{}", v1.head),
        )
        .json(&json!({ "pinned": true, "label": "avant le boss" }))
        .send()
        .await
        .unwrap();
    server
        .admin(Method::PATCH, "/api/v1/games/steam:504230")
        .json(&json!({ "aliases": ["nonsteam:celeste"] }))
        .send()
        .await
        .unwrap();
    save(
        &server,
        &pc,
        "gog:1",
        None,
        SnapshotReason::Auto,
        &[("<winDocuments>/Jeu/save", b"gog")],
    )
    .await;

    let readable = server
        .admin(Method::GET, "/admin/api/export/sauvegardes.zip")
        .send()
        .await
        .unwrap();
    assert_eq!(readable.status(), StatusCode::OK);
    assert!(
        readable.headers()[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .contains("savesync-sauvegardes-")
    );
    let bytes = readable.bytes().await.unwrap();
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    let mut names: Vec<String> = zip.file_names().map(|n| n.unwrap().into_owned()).collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            "Celeste [gog-1]/manifest.json",
            "Celeste [gog-1]/winDocuments/Jeu/save",
            "Celeste [steam-504230]/home/x",
            "Celeste [steam-504230]/manifest.json",
            "Celeste [steam-504230]/winLocalAppData/Celeste/Saves/0.celeste",
            "LISEZMOI.txt",
        ]
    );
    let mut text = String::new();
    zip.by_name("Celeste [steam-504230]/winLocalAppData/Celeste/Saves/0.celeste")
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    assert_eq!(text, "chapitre 2", "la dernière version de chaque jeu");

    let archive = server
        .admin(Method::GET, "/admin/api/export/archive.zip")
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let source_games = games(&server).await;
    let source_versions = snapshots(&server, "steam:504230").await;
    server.stop().await;

    let target_dir = tempfile::tempdir().unwrap();
    let archive_path = target_dir.path().join("archive.zip");
    std::fs::File::create(&archive_path)
        .unwrap()
        .write_all(&archive)
        .unwrap();
    let config = savesync_server::Config::for_tests(target_dir.path().join("data"));
    let report = savesync_server::archive::import(&config, &archive_path).unwrap();
    assert_eq!((report.games, report.snapshots, report.blobs), (2, 3, 7));
    assert!(report.skipped.is_empty());
    assert!(
        savesync_server::archive::import(&config, &archive_path)
            .unwrap_err()
            .contains("serveur vide")
    );

    let target = TestServer::start_in(target_dir, |_| {}).await;
    let imported = games(&target).await;
    assert_eq!(imported.len(), 2);
    for (a, b) in imported.iter().zip(&source_games) {
        assert_eq!((&a.key, &a.name, &a.aliases), (&b.key, &b.name, &b.aliases));
        assert_eq!(a.head.as_ref().unwrap().id, b.head.as_ref().unwrap().id);
    }
    let versions = snapshots(&target, "nonsteam:celeste").await;
    assert_eq!(versions.len(), source_versions.len());
    assert_eq!(versions[0].id, v2.head);
    assert!(versions[1].pinned);
    assert_eq!(versions[1].label.as_deref(), Some("avant le boss"));
    let zip = target
        .admin(
            Method::GET,
            &format!("/api/v1/games/steam:504230/snapshots/{}/zip", v1.head),
        )
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(zip)).unwrap();
    let mut text = String::new();
    zip.by_name("winLocalAppData/Celeste/Saves/0.celeste")
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    assert_eq!(text, "chapitre 1");
    assert!(audit_actions(&target).await.iter().any(|a| a == "import"));
    target.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn command_line_export_then_import() {
    let server = TestServer::start().await;
    let pc = server.pair("PC").await;
    let v1 = save(
        &server,
        &pc,
        "steam:620",
        None,
        SnapshotReason::Auto,
        &[("<home>/a", b"un")],
    )
    .await;
    save(
        &server,
        &pc,
        "steam:620",
        Some(v1.head),
        SnapshotReason::Auto,
        &[("<home>/a", b"deux")],
    )
    .await;
    let source = server.stop().await;
    let config = savesync_server::Config::for_tests(source.path().join("data"));
    let path = source.path().join("archive.zip");
    let index = savesync_server::archive::export_to_file(&config, &path).unwrap();
    assert_eq!((index.games.len(), index.blobs.len()), (1, 4));
    let again = savesync_server::archive::export_to_file(&config, &path).unwrap();
    assert_eq!(again.blobs.len(), 4, "réécrit par-dessus l'ancienne archive");
    let leftovers: Vec<_> = std::fs::read_dir(source.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    let target = tempfile::tempdir().unwrap();
    let config = savesync_server::Config::for_tests(target.path().join("data"));
    let report = savesync_server::archive::import(&config, &path).unwrap();
    assert_eq!((report.games, report.snapshots, report.blobs), (1, 2, 4));
    let server = TestServer::start_in(target, |_| {}).await;
    let list = snapshots(&server, "steam:620").await;
    assert_eq!(list.iter().map(|s| s.seq).collect::<Vec<_>>(), vec![2, 1]);
    assert_eq!(list[1].id, v1.head);
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn import_refuses_a_tampered_archive() {
    let server = TestServer::start().await;
    let pc = server.pair("PC").await;
    save(
        &server,
        &pc,
        "steam:620",
        None,
        SnapshotReason::Auto,
        &[("<home>/a", b"original")],
    )
    .await;
    let archive = server
        .admin(Method::GET, "/admin/api/export/archive.zip")
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    server.stop().await;
    let mut source = zip::ZipArchive::new(std::io::Cursor::new(archive)).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("falsifiee.zip");
    let mut out = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
    let target = format!("blobs/{}", {
        let hex = Sha256::digest(b"original").to_hex();
        format!("{}/{}/{hex}", &hex[0..2], &hex[2..4])
    });
    for i in 0..source.len() {
        let mut file = source.by_index(i).unwrap();
        let name = file.name().unwrap().into_owned();
        let mut content = Vec::new();
        file.read_to_end(&mut content).unwrap();
        if name == target {
            content = zstd::encode_all(&b"falsifie"[..], 3).unwrap();
        }
        out.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
        out.write_all(&content).unwrap();
    }
    out.finish().unwrap();
    let config = savesync_server::Config::for_tests(dir.path().join("data"));
    let error = savesync_server::archive::import(&config, &path).unwrap_err();
    assert!(error.contains("empreinte"), "{error}");
    let db = savesync_server::db::Db::open(&config.db_path).unwrap();
    let games: i64 = db.call_blocking(|conn| conn.query_row("SELECT COUNT(*) FROM games", [], |r| r.get(0)).unwrap());
    assert_eq!(games, 0, "rien n'est repris d'une archive falsifiée");
}

fn columns(conn: &rusqlite::Connection) -> Vec<(String, Vec<(String, String)>)> {
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    tables
        .into_iter()
        .map(|table| {
            let cols = conn
                .prepare(&format!("PRAGMA table_info({table})"))
                .unwrap()
                .query_map([], |r| Ok((r.get(1)?, r.get(2)?)))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            (table, cols)
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn upgrades_a_v0_1_database() {
    let server = TestServer::start().await;
    let pc = server.pair("PC").await;
    let v1 = save(
        &server,
        &pc,
        "steam:620",
        None,
        SnapshotReason::Auto,
        &[("<home>/a", b"v0.1")],
    )
    .await;
    server
        .device(
            &pc,
            Method::PATCH,
            &format!("/api/v1/games/steam:620/snapshots/{}", v1.head),
        )
        .json(&json!({ "pinned": true }))
        .send()
        .await
        .unwrap();
    let dir = server.stop().await;
    let db_path = dir.path().join("data/savesync.sqlite");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "DROP TABLE game_location_confirmations; DROP TABLE game_locations; DROP TABLE invitations; DROP INDEX snapshots_in_trash; DROP INDEX games_in_trash; DROP TABLE audit_log;
             ALTER TABLE snapshots DROP COLUMN pinned_by; ALTER TABLE snapshots DROP COLUMN conflict_with;
             ALTER TABLE snapshots DROP COLUMN deleted_at_ms; ALTER TABLE games DROP COLUMN deleted_at_ms;
             ALTER TABLE games DROP COLUMN trashed_key; ALTER TABLE games DROP COLUMN trashed_aliases;
             PRAGMA user_version = 1;",
        )
        .unwrap();
        let reference = rusqlite::Connection::open_in_memory().unwrap();
        reference
            .execute_batch(include_str!("../src/migrations/0001_initial.sql"))
            .unwrap();
        assert_eq!(columns(&conn), columns(&reference), "base ramenée au schéma de la v0.1");
    }
    let server = TestServer::start_in(dir, |_| {}).await;
    assert!(
        server.data().join("savesync.avant-schema-2").is_file(),
        "copie avant migration"
    );
    let list = snapshots(&server, "steam:620").await;
    assert_eq!(list.len(), 1);
    assert!(list[0].pinned);
    let unpin = server
        .device(
            &pc,
            Method::PATCH,
            &format!("/api/v1/games/steam:620/snapshots/{}", v1.head),
        )
        .json(&json!({ "pinned": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        unpin.status(),
        StatusCode::FORBIDDEN,
        "épinglée avant la mise à jour : administration seulement"
    );
    let v2 = save(
        &server,
        &pc,
        "steam:620",
        Some(v1.head),
        SnapshotReason::Auto,
        &[("<home>/a", b"v1")],
    )
    .await;
    assert_eq!(v2.snapshot.seq, 2);
    let login = server
        .client
        .post(server.url("/admin/login"))
        .json(&json!({ "key": ADMIN_KEY }))
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), StatusCode::NO_CONTENT);
    assert!(audit_actions(&server).await.iter().any(|a| a == "admin_login"));
    server.stop().await;
}
