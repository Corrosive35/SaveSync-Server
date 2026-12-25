use serde::{Deserialize, Serialize};

use crate::game_key::GameKey;
use crate::hash::Sha256;
use crate::ids::{DeviceId, PairingRequestId, ServerId, SnapshotId, UploadId};
use crate::pairing::{CertFingerprint, DeviceToken, PairingNonce, VerificationCode};
use crate::save_location::{NewSaveLocation, SaveLocation, SavePattern};
use crate::snapshot::{Entry, SnapshotManifest, SnapshotReason};
use crate::time::UnixMillis;

pub const API_VERSION: u32 = 1;
pub const API_PREFIX: &str = "/api/v1";
pub const DEFAULT_PORT: u16 = 7420;
pub const MDNS_SERVICE: &str = "_savesync._tcp";
pub const MDNS_SERVICE_TYPE: &str = "_savesync._tcp.local.";
pub const AUTH_SCHEME: &str = "Bearer";
pub const DEFAULT_KEEP_LAST: u32 = 20;
pub const MAX_MISSING_QUERY: usize = 10_000;
pub const MAX_DISPLAY_NAME_LEN: usize = 200;
pub const PAIRING_TTL_MS: i64 = 10 * 60 * 1000;
pub const PAIRING_POLL_INTERVAL_MS: i64 = 2_000;
pub const MAX_SNAPSHOTS_PAGE: u32 = 200;
pub const EVENTS_KEEP_ALIVE_MS: i64 = 20_000;
/// Position du premier octet d'un morceau envoyé par `PATCH /uploads/{upload_id}`.
pub const UPLOAD_OFFSET_HEADER: &str = "upload-offset";

pub mod routes {
    pub const HEALTHZ: &str = "/healthz";
    pub const INFO: &str = "/api/v1/info";
    pub const PAIR: &str = "/api/v1/pair";
    pub const PAIR_STATUS: &str = "/api/v1/pair/{request_id}";
    pub const PAIR_CONFIRM: &str = "/api/v1/pair/{request_id}/confirm";
    pub const INVITE: &str = "/api/v1/invite";
    pub const PAIRING_REQUESTS: &str = "/api/v1/pairing-requests";
    pub const PAIRING_REQUEST_APPROVE: &str = "/api/v1/pairing-requests/{request_id}/approve";
    pub const PAIRING_REQUEST_REJECT: &str = "/api/v1/pairing-requests/{request_id}/reject";
    pub const DEVICES: &str = "/api/v1/devices";
    pub const DEVICE: &str = "/api/v1/devices/{device_id}";
    pub const GAMES: &str = "/api/v1/games";
    pub const GAME: &str = "/api/v1/games/{key}";
    pub const BLOBS_MISSING: &str = "/api/v1/blobs/missing";
    pub const BLOB: &str = "/api/v1/blobs/{sha256}";
    pub const GAME_SNAPSHOTS: &str = "/api/v1/games/{key}/snapshots";
    pub const GAME_SNAPSHOT: &str = "/api/v1/games/{key}/snapshots/{snapshot_id}";
    pub const GAME_SNAPSHOT_ZIP: &str = "/api/v1/games/{key}/snapshots/{snapshot_id}/zip";
    pub const GAME_SNAPSHOT_DIFF: &str = "/api/v1/games/{key}/snapshots/{snapshot_id}/diff";
    pub const EVENTS: &str = "/api/v1/events";
    pub const UPLOADS: &str = "/api/v1/uploads";
    pub const UPLOAD: &str = "/api/v1/uploads/{upload_id}";
    pub const UPLOAD_COMPLETE: &str = "/api/v1/uploads/{upload_id}/complete";
}

pub mod mdns {
    use std::collections::HashMap;

    use thiserror::Error;

    use crate::ids::ServerId;
    use crate::pairing::CertFingerprint;

    pub const TXT_SERVER_ID: &str = "id";
    pub const TXT_SERVER_VERSION: &str = "v";
    pub const TXT_API_VERSION: &str = "api";
    pub const TXT_FINGERPRINT: &str = "fp";

    /// Non authentifié : sert à reconnaître un serveur déjà relié, jamais à lui faire confiance.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct TxtRecord {
        pub server_id: ServerId,
        pub server_version: String,
        pub api_version: u32,
        pub fingerprint: CertFingerprint,
    }

    impl TxtRecord {
        pub fn to_properties(&self) -> Vec<(&'static str, String)> {
            vec![
                (TXT_SERVER_ID, self.server_id.to_string()),
                (TXT_SERVER_VERSION, self.server_version.clone()),
                (TXT_API_VERSION, self.api_version.to_string()),
                (TXT_FINGERPRINT, self.fingerprint.to_string()),
            ]
        }

        pub fn from_properties<'a>(properties: impl IntoIterator<Item = (&'a str, &'a str)>) -> Result<Self, TxtError> {
            let map: HashMap<&str, &str> = properties.into_iter().collect();
            let get = |key: &'static str| map.get(key).copied().ok_or(TxtError::Missing(key));
            Ok(Self {
                server_id: get(TXT_SERVER_ID)?
                    .parse()
                    .map_err(|_| TxtError::Invalid(TXT_SERVER_ID))?,
                server_version: get(TXT_SERVER_VERSION)?.to_owned(),
                api_version: get(TXT_API_VERSION)?
                    .parse()
                    .map_err(|_| TxtError::Invalid(TXT_API_VERSION))?,
                fingerprint: get(TXT_FINGERPRINT)?
                    .parse()
                    .map_err(|_| TxtError::Invalid(TXT_FINGERPRINT))?,
            })
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq, Error)]
    pub enum TxtError {
        #[error("annonce mDNS : clé « {0} » absente")]
        Missing(&'static str),
        #[error("annonce mDNS : valeur de « {0} » invalide")]
        Invalid(&'static str),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerInfo {
    pub server_id: ServerId,
    pub name: String,
    pub server_version: String,
    pub api_version: u32,
    pub manifest_format_version: u32,
    /// Indicative : la référence est le certificat vu pendant la poignée de main TLS.
    pub tls_fingerprint: CertFingerprint,
    /// Absent d'un serveur v0.1 : l'app n'envoie que ce que son serveur annonce.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<ServerFeature>,
}

impl ServerInfo {
    pub fn supports(&self, feature: ServerFeature) -> bool {
        self.features.contains(&feature)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerFeature {
    WinRegistry,
    Invitations,
    ResumableUploads,
    SaveLocations,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    Windows,
    Linux,
    #[serde(rename = "steamos")]
    SteamOs,
    #[serde(rename = "macos")]
    MacOs,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairRequest {
    pub device_name: String,
    pub platform: Platform,
    pub app_version: String,
    pub nonce_commitment: Sha256,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairResponse {
    /// Secret : il permet de récupérer le jeton.
    pub request_id: PairingRequestId,
    pub server_nonce: PairingNonce,
    pub expires_at_ms: UnixMillis,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairConfirmRequest {
    pub client_nonce: PairingNonce,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PairStatus {
    AwaitingConfirmation {
        expires_at_ms: UnixMillis,
    },
    Pending {
        expires_at_ms: UnixMillis,
    },
    /// Le jeton n'est remis qu'une fois ; les lectures suivantes renvoient `expired`.
    Approved {
        device_id: DeviceId,
        token: DeviceToken,
    },
    Rejected,
    Expired,
    #[serde(other)]
    Unknown,
}

/// Relie l'appareil sans approbation : la preuve montre qu'il connaît le code d'une invitation en cours.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteRequest {
    pub device_name: String,
    pub platform: Platform,
    pub app_version: String,
    pub client_nonce: PairingNonce,
    pub proof: Sha256,
}

/// L'app vérifie `server_proof` avant de garder le jeton : sinon ce n'est pas le serveur de l'invitation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteResponse {
    pub device_id: DeviceId,
    pub token: DeviceToken,
    pub server_proof: Sha256,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingRequestInfo {
    pub id: PairingRequestId,
    pub device_name: String,
    pub platform: Platform,
    pub app_version: String,
    pub verification_code: VerificationCode,
    pub created_at_ms: UnixMillis,
    pub expires_at_ms: UnixMillis,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingRequestList {
    pub requests: Vec<PairingRequestInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub id: DeviceId,
    pub name: String,
    pub platform: Platform,
    pub app_version: String,
    pub paired_at_ms: UnixMillis,
    pub last_seen_at_ms: Option<UnixMillis>,
    #[serde(default)]
    pub is_current: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceList {
    pub devices: Vec<DeviceInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameSummary {
    pub key: GameKey,
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<GameKey>,
    pub head: Option<SnapshotSummary>,
    pub snapshot_count: u64,
    #[serde(default)]
    pub needs_review: bool,
    pub keep_last: u32,
    #[serde(
        default,
        deserialize_with = "crate::save_location::lenient_locations",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub save_locations: Vec<SaveLocation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameList {
    pub games: Vec<GameSummary>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateGameRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aliases: Option<Vec<GameKey>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_last: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_review: Option<bool>,
    /// Appliqués après les retraits, dans la même transaction : retirer puis ajouter un motif le remplace. Sinon, un
    /// motif déjà présent n'est jamais « déconfirmé » par un ajout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub add_save_locations: Option<Vec<NewSaveLocation>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remove_save_locations: Option<Vec<SavePattern>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingBlobsRequest {
    pub blobs: Vec<Sha256>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingBlobsResponse {
    pub missing: Vec<Sha256>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateUploadRequest {
    pub sha256: Sha256,
    pub size: u64,
}

/// `offset` : octets déjà reçus, à partir desquels reprendre.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadSession {
    pub id: UploadId,
    pub sha256: Sha256,
    pub size: u64,
    pub offset: u64,
    pub expires_at_ms: UnixMillis,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSnapshotRequest {
    pub parent: Option<SnapshotId>,
    pub reason: SnapshotReason,
    pub captured_at_ms: UnixMillis,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub game_name: Option<String>,
    pub entries: Vec<Entry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotSummary {
    pub id: SnapshotId,
    pub game: GameKey,
    pub seq: u64,
    pub parent: Option<SnapshotId>,
    pub device: DeviceId,
    #[serde(default)]
    pub device_name: Option<String>,
    pub created_at_ms: UnixMillis,
    pub captured_at_ms: UnixMillis,
    pub reason: SnapshotReason,
    pub file_count: u64,
    pub total_size: u64,
    pub manifest_sha256: Sha256,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSnapshotResponse {
    pub snapshot: SnapshotSummary,
    pub head: SnapshotId,
    pub needs_review: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListSnapshotsQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_seq: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotList {
    pub snapshots: Vec<SnapshotSummary>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateSnapshotRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotDetail {
    pub snapshot: SnapshotSummary,
    /// Pour vérifier son empreinte, relire plutôt le blob `manifest_sha256`.
    pub manifest: SnapshotManifest,
}

/// Rien n'est rejoué : relire `GET /games` après chaque connexion et à chaque `Resync`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerEvent {
    SnapshotCreated {
        snapshot: SnapshotSummary,
    },
    HeadChanged {
        game: GameKey,
        head: Option<SnapshotId>,
    },
    NeedsReview {
        game: GameKey,
        needs_review: bool,
    },
    PairingRequested {
        request: PairingRequestInfo,
    },
    /// Jeu renommé, fusionné, supprimé ou restauré : la liste est à relire.
    GamesChanged,
    /// Appareil relié (invitation, appairage) ou retiré.
    DevicesChanged,
    /// Des événements ont été perdus (client trop lent) : tout relire.
    Resync,
    #[serde(other)]
    Unknown,
}

impl ServerEvent {
    pub const fn name(&self) -> &'static str {
        match self {
            Self::SnapshotCreated { .. } => "snapshot_created",
            Self::HeadChanged { .. } => "head_changed",
            Self::NeedsReview { .. } => "needs_review",
            Self::PairingRequested { .. } => "pairing_requested",
            Self::GamesChanged => "games_changed",
            Self::DevicesChanged => "devices_changed",
            Self::Resync => "resync",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    BadRequest,
    InvalidGameKey,
    InvalidPath,
    InvalidManifest,
    Unauthorized,
    Forbidden,
    NotFound,
    HeadMoved,
    AliasInUse,
    MissingBlobs,
    HashMismatch,
    PayloadTooLarge,
    InsufficientStorage,
    PairingInvalid,
    PairingExpired,
    PairingRejected,
    RateLimited,
    Internal,
    UploadOffsetMismatch,
    TooManyLocations,
    #[serde(other)]
    Unknown,
}

impl ErrorCode {
    pub const fn http_status(self) -> u16 {
        match self {
            Self::BadRequest | Self::InvalidGameKey | Self::PairingInvalid => 400,
            Self::Unauthorized => 401,
            Self::Forbidden | Self::PairingRejected => 403,
            Self::NotFound => 404,
            Self::HeadMoved | Self::AliasInUse | Self::UploadOffsetMismatch | Self::TooManyLocations => 409,
            Self::PairingExpired => 410,
            Self::PayloadTooLarge => 413,
            Self::InvalidPath | Self::InvalidManifest | Self::MissingBlobs | Self::HashMismatch => 422,
            Self::RateLimited => 429,
            Self::Internal | Self::Unknown => 500,
            Self::InsufficientStorage => 507,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub code: ErrorCode,
    /// Pour les journaux, pas pour l'interface : elle choisit son texte d'après `code`.
    pub message: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<Sha256>,
    /// Pour `upload_offset_mismatch` : la position où reprendre.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
}

impl ErrorBody {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            missing: Vec::new(),
            offset: None,
        }
    }
}

/// Se lit aussi comme un [`ErrorBody`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictBody {
    pub code: ErrorCode,
    pub message: String,
    pub head: SnapshotSummary,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logical_path::LogicalPath;

    fn summary() -> SnapshotSummary {
        SnapshotSummary {
            id: "019ad2a4-6c00-7000-8000-000000000002".parse().unwrap(),
            game: "steam:504230".parse().unwrap(),
            seq: 2,
            parent: None,
            device: "6f1c3c4e-1f43-4a6b-9a54-1f0b8a2f6c11".parse().unwrap(),
            device_name: Some("PC Salon".into()),
            created_at_ms: UnixMillis(1_764_424_800_000),
            captured_at_ms: UnixMillis(1_764_424_790_000),
            reason: SnapshotReason::Auto,
            file_count: 2,
            total_size: 14,
            manifest_sha256: Sha256::digest(b"manifest"),
            pinned: false,
            label: None,
        }
    }

    fn round_trip<T>(value: &T) -> serde_json::Value
    where
        T: Serialize + for<'de> Deserialize<'de> + PartialEq + std::fmt::Debug,
    {
        let json = serde_json::to_value(value).unwrap();
        let back: T = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(&back, value);
        json
    }

    #[test]
    fn routes_share_the_prefix() {
        let all = [
            routes::INFO,
            routes::PAIR,
            routes::PAIR_STATUS,
            routes::PAIR_CONFIRM,
            routes::INVITE,
            routes::PAIRING_REQUESTS,
            routes::PAIRING_REQUEST_APPROVE,
            routes::PAIRING_REQUEST_REJECT,
            routes::DEVICES,
            routes::DEVICE,
            routes::GAMES,
            routes::GAME,
            routes::BLOBS_MISSING,
            routes::BLOB,
            routes::GAME_SNAPSHOTS,
            routes::GAME_SNAPSHOT,
            routes::GAME_SNAPSHOT_ZIP,
            routes::GAME_SNAPSHOT_DIFF,
            routes::EVENTS,
            routes::UPLOADS,
            routes::UPLOAD,
            routes::UPLOAD_COMPLETE,
        ];
        for route in all {
            assert!(route.starts_with(API_PREFIX), "{route}");
        }
        assert!(!routes::HEALTHZ.starts_with(API_PREFIX));
        assert_eq!(MDNS_SERVICE_TYPE, format!("{MDNS_SERVICE}.local."));
    }

    #[test]
    fn create_snapshot_request_shape() {
        let request = CreateSnapshotRequest {
            parent: None,
            reason: SnapshotReason::Manual,
            captured_at_ms: UnixMillis(5),
            game_name: None,
            entries: vec![Entry {
                path: LogicalPath::parse("<winAppData>/Celeste/0.celeste").unwrap(),
                sha256: Sha256::digest(b""),
                size: 0,
                mtime_ms: UnixMillis(1),
            }],
        };
        let json = round_trip(&request);
        assert_eq!(json["parent"], serde_json::Value::Null);
        assert_eq!(json["reason"], "manual");
        assert!(json.get("game_name").is_none());
        assert_eq!(json["entries"][0]["path"], "<winAppData>/Celeste/0.celeste");
        let bad = json.to_string().replace("Celeste/0", "../0");
        assert!(serde_json::from_str::<CreateSnapshotRequest>(&bad).is_err());
    }

    #[test]
    fn pair_status_is_tagged() {
        let approved = PairStatus::Approved {
            device_id: "6f1c3c4e-1f43-4a6b-9a54-1f0b8a2f6c11".parse().unwrap(),
            token: DeviceToken::from_bytes([1; 32]),
        };
        let json = round_trip(&approved);
        assert_eq!(json["status"], "approved");
        assert_eq!(json["token"], format!("sst_{}", "01".repeat(32)));
        assert_eq!(
            round_trip(&PairStatus::Rejected),
            serde_json::json!({ "status": "rejected" })
        );
        let pending = round_trip(&PairStatus::Pending {
            expires_at_ms: UnixMillis(9),
        });
        assert_eq!(pending, serde_json::json!({ "status": "pending", "expires_at_ms": 9 }));
        let future: PairStatus = serde_json::from_str(r#"{"status":"something_new"}"#).unwrap();
        assert_eq!(future, PairStatus::Unknown);
    }

    #[test]
    fn errors_and_conflicts() {
        let body = ErrorBody {
            missing: vec![Sha256::digest(b"x")],
            ..ErrorBody::new(ErrorCode::MissingBlobs, "x")
        };
        let json = round_trip(&body);
        assert_eq!(json["code"], "missing_blobs");
        assert!(
            round_trip(&ErrorBody::new(ErrorCode::NotFound, ""))
                .get("missing")
                .is_none()
        );

        let conflict = ConflictBody {
            code: ErrorCode::HeadMoved,
            message: "tête déplacée".into(),
            head: summary(),
        };
        let text = serde_json::to_string(&conflict).unwrap();
        let as_error: ErrorBody = serde_json::from_str(&text).unwrap();
        assert_eq!(as_error.code.http_status(), 409);

        let mismatch = ErrorBody {
            offset: Some(8_388_608),
            ..ErrorBody::new(ErrorCode::UploadOffsetMismatch, "position")
        };
        let json = round_trip(&mismatch);
        assert_eq!(json["code"], "upload_offset_mismatch");
        assert_eq!(json["offset"], 8_388_608);
        assert_eq!(mismatch.code.http_status(), 409);
        let from_v13: ErrorBody = serde_json::from_str(r#"{"code":"head_moved","message":"x"}"#).unwrap();
        assert_eq!(from_v13.offset, None);

        let unknown: ErrorCode = serde_json::from_str("\"quota_exceeded\"").unwrap();
        assert_eq!(unknown, ErrorCode::Unknown);
        assert_eq!(ErrorCode::InsufficientStorage.http_status(), 507);
    }

    #[test]
    fn server_features_are_optional_and_tolerant() {
        let info = ServerInfo {
            server_id: "6f1c3c4e-1f43-4a6b-9a54-1f0b8a2f6c11".parse().unwrap(),
            name: "Tower".into(),
            server_version: "0.2.0".into(),
            api_version: API_VERSION,
            manifest_format_version: 1,
            tls_fingerprint: CertFingerprint::from_der(b"cert"),
            features: vec![ServerFeature::WinRegistry],
        };
        let json = round_trip(&info);
        assert_eq!(json["features"], serde_json::json!(["win_registry"]));
        assert!(info.supports(ServerFeature::WinRegistry));

        let mut old = json.clone();
        old.as_object_mut().unwrap().remove("features");
        let from_v01: ServerInfo = serde_json::from_value(old).unwrap();
        assert!(from_v01.features.is_empty());
        assert!(!from_v01.supports(ServerFeature::WinRegistry));
        let v01_json = serde_json::to_value(&from_v01).unwrap();
        assert!(
            v01_json.get("features").is_none(),
            "rien d'envoyé quand la liste est vide"
        );

        let mut future = json;
        future["features"] = serde_json::json!(["win_registry", "chunked_upload"]);
        let newer: ServerInfo = serde_json::from_value(future).unwrap();
        assert_eq!(newer.features, [ServerFeature::WinRegistry, ServerFeature::Unknown]);
    }

    #[test]
    fn invite_shapes() {
        let request = InviteRequest {
            device_name: "Steam Deck".into(),
            platform: Platform::SteamOs,
            app_version: "0.3.0".into(),
            client_nonce: PairingNonce::from_bytes([3; 32]),
            proof: Sha256::digest(b"preuve"),
        };
        let json = round_trip(&request);
        assert_eq!(json["platform"], "steamos");
        assert_eq!(json["client_nonce"], "03".repeat(32));
        let response = round_trip(&InviteResponse {
            device_id: "6f1c3c4e-1f43-4a6b-9a54-1f0b8a2f6c11".parse().unwrap(),
            token: DeviceToken::from_bytes([1; 32]),
            server_proof: Sha256::digest(b"serveur"),
        });
        assert_eq!(response["token"], format!("sst_{}", "01".repeat(32)));
        let feature: ServerFeature = serde_json::from_str("\"invitations\"").unwrap();
        assert_eq!(feature, ServerFeature::Invitations);
    }

    #[test]
    fn upload_shapes() {
        let request = round_trip(&CreateUploadRequest {
            sha256: Sha256::digest(b"gros fichier"),
            size: 104_857_600,
        });
        assert_eq!(request["size"], 104_857_600);
        let session = round_trip(&UploadSession {
            id: "0b5c5a3e-8a43-4c2b-9f6e-2d1e3c4b5a69".parse().unwrap(),
            sha256: Sha256::digest(b"gros fichier"),
            size: 104_857_600,
            offset: 8_388_608,
            expires_at_ms: UnixMillis(1_764_511_200_000),
        });
        assert_eq!(session["id"], "0b5c5a3e-8a43-4c2b-9f6e-2d1e3c4b5a69");
        assert_eq!(session["offset"], 8_388_608);
        assert_eq!(session["expires_at_ms"], 1_764_511_200_000_i64);
        let feature: ServerFeature = serde_json::from_str("\"resumable_uploads\"").unwrap();
        assert_eq!(feature, ServerFeature::ResumableUploads);
    }

    #[test]
    fn platform_names() {
        assert_eq!(serde_json::to_string(&Platform::SteamOs).unwrap(), "\"steamos\"");
        assert_eq!(serde_json::to_string(&Platform::MacOs).unwrap(), "\"macos\"");
        assert_eq!(
            serde_json::from_str::<Platform>("\"freebsd\"").unwrap(),
            Platform::Unknown
        );
    }

    #[test]
    fn game_summary_and_update() {
        let game = GameSummary {
            key: "steam:504230".parse().unwrap(),
            name: "Celeste".into(),
            aliases: vec!["nonsteam:celeste".parse().unwrap()],
            head: Some(summary()),
            snapshot_count: 2,
            needs_review: false,
            keep_last: DEFAULT_KEEP_LAST,
            save_locations: Vec::new(),
        };
        let json = round_trip(&GameList { games: vec![game] });
        assert!(json["games"][0].get("save_locations").is_none());
        let update = UpdateGameRequest {
            keep_last: Some(5),
            ..Default::default()
        };
        assert_eq!(round_trip(&update), serde_json::json!({ "keep_last": 5 }));
    }

    #[test]
    fn save_locations_shapes() {
        use crate::save_location::{LocationSource, SaveLocationKind};

        let location = SaveLocation {
            pattern: SavePattern::parse("<winAppData>/Geoplanetical/saves/*.gsav").unwrap(),
            kind: SaveLocationKind::Save,
            source: LocationSource::SteamCloud,
            confirmed: true,
            added_by: None,
            added_at_ms: UnixMillis(7),
        };
        let game = GameSummary {
            key: "steam:1".parse().unwrap(),
            name: "Geoplanetical".into(),
            aliases: Vec::new(),
            head: None,
            snapshot_count: 1,
            needs_review: false,
            keep_last: DEFAULT_KEEP_LAST,
            save_locations: vec![location.clone()],
        };
        let mut json = round_trip(&game);
        assert_eq!(json["save_locations"][0]["kind"], "save");

        json["save_locations"] = serde_json::json!([
            { "pattern": "<winRegistry>/HKEY_CURRENT_USER/Software/Jeu.reg", "kind": "save", "source": "user",
              "confirmed": true, "added_at_ms": 1 },
            "illisible",
            json["save_locations"][0].clone(),
            { "pattern": "<home>/Jeu/x", "kind": "mirror", "source": "ai", "added_at_ms": 2, "extra": 1 }
        ]);
        let tolerant: GameSummary = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(tolerant.save_locations.len(), 2);
        assert_eq!(tolerant.save_locations[0], location);
        assert_eq!(tolerant.save_locations[1].kind, SaveLocationKind::Unknown);

        json["save_locations"] = serde_json::Value::Null;
        let null: GameSummary = serde_json::from_value(json.clone()).unwrap();
        assert!(null.save_locations.is_empty());
        json.as_object_mut().unwrap().remove("save_locations");
        let from_v14: GameSummary = serde_json::from_value(json).unwrap();
        assert!(from_v14.save_locations.is_empty());

        let update = UpdateGameRequest {
            add_save_locations: Some(vec![NewSaveLocation {
                pattern: location.pattern.clone(),
                kind: SaveLocationKind::Save,
                source: LocationSource::SteamCloud,
                confirmed: true,
            }]),
            remove_save_locations: Some(vec![SavePattern::parse("<winAppData>/Geoplanetical/*.sav").unwrap()]),
            ..Default::default()
        };
        assert_eq!(
            round_trip(&update),
            serde_json::json!({
                "add_save_locations": [{ "pattern": "<winAppData>/Geoplanetical/saves/*.gsav", "kind": "save",
                                         "source": "steam_cloud", "confirmed": true }],
                "remove_save_locations": ["<winAppData>/Geoplanetical/*.sav"]
            })
        );
        assert!(serde_json::from_str::<UpdateGameRequest>(r#"{"remove_save_locations":["<home>/**"]}"#).is_err());

        let feature: ServerFeature = serde_json::from_str("\"save_locations\"").unwrap();
        assert_eq!(feature, ServerFeature::SaveLocations);
        let code: ErrorCode = serde_json::from_str("\"too_many_locations\"").unwrap();
        assert_eq!(code.http_status(), 409);
    }

    #[test]
    fn update_snapshot_shape() {
        let pin = UpdateSnapshotRequest {
            pinned: Some(true),
            ..Default::default()
        };
        assert_eq!(round_trip(&pin), serde_json::json!({ "pinned": true }));
        let clear = UpdateSnapshotRequest {
            label: Some(String::new()),
            ..Default::default()
        };
        assert_eq!(round_trip(&clear), serde_json::json!({ "label": "" }));
    }

    #[test]
    fn server_events_are_tagged() {
        let created = ServerEvent::SnapshotCreated { snapshot: summary() };
        let json = round_trip(&created);
        assert_eq!(json["type"], created.name());
        assert_eq!(json["snapshot"]["seq"], 2);
        let head = round_trip(&ServerEvent::HeadChanged {
            game: "steam:504230".parse().unwrap(),
            head: None,
        });
        assert_eq!(
            head,
            serde_json::json!({ "type": "head_changed", "game": "steam:504230", "head": null })
        );
        assert_eq!(
            round_trip(&ServerEvent::GamesChanged),
            serde_json::json!({ "type": "games_changed" })
        );
        assert_eq!(
            round_trip(&ServerEvent::DevicesChanged),
            serde_json::json!({ "type": "devices_changed" })
        );
        let future: ServerEvent = serde_json::from_str(r#"{"type":"quota_reached","game":"x"}"#).unwrap();
        assert_eq!(future, ServerEvent::Unknown);
    }

    #[test]
    fn mdns_txt_round_trip() {
        let record = mdns::TxtRecord {
            server_id: "6f1c3c4e-1f43-4a6b-9a54-1f0b8a2f6c11".parse().unwrap(),
            server_version: "0.1.0".into(),
            api_version: API_VERSION,
            fingerprint: CertFingerprint::from_der(b"cert"),
        };
        let properties = record.to_properties();
        for (_, value) in &properties {
            assert!(value.len() <= 255, "une chaîne TXT fait au plus 255 octets");
        }
        let borrowed = properties
            .iter()
            .map(|(k, v)| (*k, v.as_str()))
            .chain([("autre", "ignoré")]);
        assert_eq!(mdns::TxtRecord::from_properties(borrowed), Ok(record));
        assert_eq!(
            mdns::TxtRecord::from_properties([("id", "x")]),
            Err(mdns::TxtError::Invalid(mdns::TXT_SERVER_ID))
        );
        assert_eq!(
            mdns::TxtRecord::from_properties([]),
            Err(mdns::TxtError::Missing(mdns::TXT_SERVER_ID))
        );
    }
}
