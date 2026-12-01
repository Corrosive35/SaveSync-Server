mod common;

use std::time::Duration;

use common::TestServer;
use reqwest::{Method, StatusCode};
use savesync_core::api::{
    ErrorBody, ErrorCode, InviteRequest, InviteResponse, Platform, ServerEvent, ServerFeature, ServerInfo,
};
use savesync_core::invite::{InviteCode, InviteLink, proofs_match};
use savesync_core::pairing::{CertFingerprint, PairingNonce};
use savesync_server::api::invitations::{InvitationCreated, InvitationList, MAX_FAILED_ATTEMPTS};

async fn invite(server: &TestServer) -> InvitationCreated {
    let response = server
        .admin(Method::POST, "/admin/api/invitations")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    response.json().await.unwrap()
}

fn request(server: &TestServer, code: &InviteCode, fingerprint: &CertFingerprint, name: &str) -> InviteRequest {
    let key = code.derive_key(&server.server.as_ref().unwrap().info.server_id);
    let nonce = PairingNonce::generate().unwrap();
    InviteRequest {
        device_name: name.into(),
        platform: Platform::SteamOs,
        app_version: "0.3.0".into(),
        client_nonce: nonce,
        proof: key.client_proof(fingerprint, &nonce),
    }
}

async fn accept(server: &TestServer, request: &InviteRequest) -> reqwest::Response {
    server
        .client
        .post(server.url("/api/v1/invite"))
        .json(request)
        .send()
        .await
        .unwrap()
}

async fn refused(response: reqwest::Response) {
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let body: ErrorBody = response.json().await.unwrap();
    assert_eq!(body.code, ErrorCode::PairingRejected);
}

async fn invitations(server: &TestServer) -> InvitationList {
    server
        .admin(Method::GET, "/admin/api/invitations")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invitation_links_a_device_without_approval_and_proves_the_server() {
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
    assert!(info.supports(ServerFeature::Invitations));

    let created = invite(&server).await;
    let link: InviteLink = created.link.parse().unwrap();
    assert_eq!(link.fingerprint, server.fingerprint());
    assert_eq!(link.server.as_deref(), Some(server.base.trim_start_matches("https://")));
    let code: InviteCode = created.code.parse().unwrap();
    assert_eq!(code, link.code);
    let ttl = created.expires_at_ms - savesync_core::UnixMillis::now().0;
    assert!((23 * 3600 * 1000..=24 * 3600 * 1000).contains(&ttl), "{ttl}");

    let request = request(&server, &code, &server.fingerprint(), "Steam Deck");
    let response = accept(&server, &request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let linked: InviteResponse = response.json().await.unwrap();
    let key = code.derive_key(&info.server_id);
    let expected = key.server_proof(&server.fingerprint(), &request.client_nonce, &linked.device_id);
    assert!(proofs_match(&linked.server_proof, &expected));
    let impostor = CertFingerprint::from_der(b"faux serveur");
    assert!(!proofs_match(
        &linked.server_proof,
        &key.server_proof(&impostor, &request.client_nonce, &linked.device_id)
    ));

    let games = server
        .device(linked.token.expose_secret(), Method::GET, "/api/v1/games")
        .send()
        .await
        .unwrap();
    assert_eq!(games.status(), StatusCode::OK);
    let pending: serde_json::Value = server
        .admin(Method::GET, "/api/v1/pairing-requests")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        pending["requests"],
        serde_json::json!([]),
        "aucune approbation demandée"
    );

    let list = invitations(&server).await;
    assert_eq!(list.invitations.len(), 1);
    assert_eq!(list.invitations[0].status, "used");
    assert_eq!(list.invitations[0].device_name.as_deref(), Some("Steam Deck"));

    refused(accept(&server, &request).await).await;

    let audit: serde_json::Value = server
        .admin(Method::GET, "/admin/api/audit")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let actions: Vec<&str> = audit["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["action"].as_str().unwrap())
        .collect();
    assert!(actions.contains(&"invitation_created"), "{actions:?}");
    assert!(actions.contains(&"invitation_used"), "{actions:?}");
    assert!(actions.contains(&"invitation_failed"), "{actions:?}");

    let dir = server.stop().await;
    let secret = code.expose_secret();
    for entry in std::fs::read_dir(dir.path().join("data")).unwrap().flatten() {
        if entry.path().is_file() {
            let bytes = std::fs::read(entry.path()).unwrap();
            assert!(
                !bytes.windows(secret.len()).any(|w| w == secret.as_bytes()),
                "code en clair dans {}",
                entry.path().display()
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_uses_link_a_single_device() {
    let server = TestServer::start().await;
    let created = invite(&server).await;
    let code: InviteCode = created.code.parse().unwrap();
    let requests: Vec<InviteRequest> = (0..8)
        .map(|n| request(&server, &code, &server.fingerprint(), &format!("Appareil {n}")))
        .collect();
    let responses = futures_join(&server, &requests).await;
    let ok = responses.iter().filter(|s| **s == StatusCode::OK).count();
    assert_eq!(ok, 1, "{responses:?}");
    assert!(
        responses
            .iter()
            .all(|s| *s == StatusCode::OK || *s == StatusCode::FORBIDDEN)
    );
    let devices: serde_json::Value = server
        .admin(Method::GET, "/api/v1/devices")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(devices["devices"].as_array().unwrap().len(), 1);
}

async fn futures_join(server: &TestServer, requests: &[InviteRequest]) -> Vec<StatusCode> {
    let mut tasks = Vec::new();
    for request in requests {
        let client = server.client.clone();
        let url = server.url("/api/v1/invite");
        let request = request.clone();
        tasks.push(tokio::spawn(async move {
            client.post(url).json(&request).send().await.unwrap().status()
        }));
    }
    let mut statuses = Vec::new();
    for task in tasks {
        statuses.push(task.await.unwrap());
    }
    statuses
}

#[tokio::test(flavor = "multi_thread")]
async fn expired_revoked_and_wrong_codes_are_refused() {
    let server = TestServer::start().await;
    let fingerprint = server.fingerprint();

    let expired = invite(&server).await;
    server.server.as_ref().unwrap().state.db.call_blocking(|conn| {
        conn.execute("UPDATE invitations SET expires_at_ms = 1", []).unwrap();
    });
    let code: InviteCode = expired.code.parse().unwrap();
    refused(accept(&server, &request(&server, &code, &fingerprint, "Deck")).await).await;
    assert!(invitations(&server).await.invitations.is_empty());

    let revoked = invite(&server).await;
    let path = format!("/admin/api/invitations/{}", revoked.id);
    let response = server.admin(Method::DELETE, &path).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let again = server.admin(Method::DELETE, &path).send().await.unwrap();
    assert_eq!(again.status(), StatusCode::NOT_FOUND);
    let code: InviteCode = revoked.code.parse().unwrap();
    refused(accept(&server, &request(&server, &code, &fingerprint, "Deck")).await).await;

    let live = invite(&server).await;
    let code: InviteCode = live.code.parse().unwrap();
    let wrong = InviteCode::generate().unwrap();
    refused(accept(&server, &request(&server, &wrong, &fingerprint, "Deck")).await).await;

    let other_server = CertFingerprint::from_der(b"certificat d'un faux serveur");
    refused(accept(&server, &request(&server, &code, &other_server, "Deck")).await).await;

    let ok = accept(&server, &request(&server, &code, &fingerprint, "Deck")).await;
    assert_eq!(
        ok.status(),
        StatusCode::OK,
        "deux essais ratés ne bloquent pas l'invitation"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn too_many_failures_burn_the_invitation_and_the_address_is_slowed_down() {
    let server = TestServer::start().await;
    let fingerprint = server.fingerprint();
    let created = invite(&server).await;
    let code: InviteCode = created.code.parse().unwrap();
    for _ in 0..MAX_FAILED_ATTEMPTS {
        let wrong = InviteCode::generate().unwrap();
        refused(accept(&server, &request(&server, &wrong, &fingerprint, "Intrus")).await).await;
    }
    refused(accept(&server, &request(&server, &code, &fingerprint, "Deck")).await).await;
    assert!(invitations(&server).await.invitations.is_empty());

    let mut limited = false;
    for _ in 0..20 {
        let response = accept(&server, &request(&server, &code, &fingerprint, "Deck")).await;
        if response.status() == StatusCode::TOO_MANY_REQUESTS {
            limited = true;
            break;
        }
    }
    assert!(limited, "essais limités par adresse");
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_administration_invites_and_the_web_sees_new_devices() {
    let server = TestServer::start().await;
    let token = server.pair("PC").await;
    let as_device = server
        .device(&token, Method::POST, "/admin/api/invitations")
        .send()
        .await
        .unwrap();
    assert_eq!(as_device.status(), StatusCode::FORBIDDEN);
    let anonymous = server
        .client
        .post(server.url("/admin/api/invitations"))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
    let listed = server
        .device(&token, Method::GET, "/admin/api/invitations")
        .send()
        .await
        .unwrap();
    assert_eq!(listed.status(), StatusCode::FORBIDDEN);

    let mut stream = server
        .admin(Method::GET, "/api/v1/events")
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .unwrap();
    let created = invite(&server).await;
    let code: InviteCode = created.code.parse().unwrap();
    let response = accept(&server, &request(&server, &code, &server.fingerprint(), "Deck")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut buffer = String::new();
    loop {
        let chunk = tokio::time::timeout(Duration::from_secs(10), stream.chunk())
            .await
            .expect("événement attendu")
            .unwrap()
            .expect("flux ouvert");
        buffer.push_str(&String::from_utf8_lossy(&chunk));
        if let Some(line) = buffer.lines().find(|l| l.starts_with("data:")) {
            let event: ServerEvent = serde_json::from_str(line.trim_start_matches("data:").trim()).unwrap();
            assert_eq!(event, ServerEvent::DevicesChanged);
            break;
        }
    }
}
