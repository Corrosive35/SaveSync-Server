use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, header};
use rusqlite::{Connection, OptionalExtension, params};
use savesync_core::Sha256;
use savesync_core::ids::DeviceId;
use savesync_core::pairing::{DeviceToken, TOKEN_PREFIX};
use savesync_core::time::UnixMillis;

use crate::db::{self, DEFAULT_USER_ID, meta_keys};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

pub const SESSION_COOKIE: &str = "savesync_admin";
/// Anti-CSRF : un autre site ne peut pas ajouter cet en-tête sans CORS, que le serveur ne donne jamais.
pub const ADMIN_HEADER: &str = "x-savesync-admin";
pub const SESSION_TTL_MS: i64 = 30 * 24 * 3600 * 1000;
const LAST_SEEN_RESOLUTION_MS: i64 = 60_000;

const KEY_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceAuth {
    pub id: DeviceId,
    pub user_id: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Principal {
    Device(DeviceAuth),
    Admin,
}

impl Principal {
    pub fn user_id(&self) -> i64 {
        match self {
            Self::Device(device) => device.user_id,
            Self::Admin => DEFAULT_USER_ID,
        }
    }

    pub fn device(&self) -> Option<DeviceId> {
        match self {
            Self::Device(device) => Some(device.id),
            Self::Admin => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct DeviceOnly(pub DeviceAuth);

#[derive(Debug, Clone, Copy)]
pub struct AdminOnly;

impl FromRequestParts<AppState> for Principal {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        authenticate(&parts.headers, &parts.method, state).await
    }
}

impl FromRequestParts<AppState> for DeviceOnly {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        match authenticate(&parts.headers, &parts.method, state).await? {
            Principal::Device(device) => Ok(Self(device)),
            Principal::Admin => Err(ApiError::forbidden("réservé aux appareils reliés")),
        }
    }
}

impl FromRequestParts<AppState> for AdminOnly {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        match authenticate(&parts.headers, &parts.method, state).await? {
            Principal::Admin => Ok(Self),
            Principal::Device(_) => Err(ApiError::forbidden("réservé à l'administration")),
        }
    }
}

pub(crate) async fn authenticate(headers: &HeaderMap, method: &Method, state: &AppState) -> ApiResult<Principal> {
    if let Some(value) = headers.get(header::AUTHORIZATION) {
        let value = value.to_str().map_err(|_| ApiError::unauthorized())?;
        let (scheme, credential) = value.split_once(' ').ok_or_else(ApiError::unauthorized)?;
        if !scheme.eq_ignore_ascii_case(savesync_core::api::AUTH_SCHEME) {
            return Err(ApiError::unauthorized());
        }
        let credential = credential.trim().to_owned();
        if credential.starts_with(TOKEN_PREFIX) {
            let token: DeviceToken = credential.parse().map_err(|_| ApiError::unauthorized())?;
            let hash = token.hash().to_hex();
            let device = state.db.call(move |conn| Ok(lookup_device(conn, &hash)?)).await?;
            return device.map(Principal::Device).ok_or_else(ApiError::unauthorized);
        }
        let valid = state
            .db
            .call(move |conn| Ok(verify_admin_key(conn, &credential)?))
            .await?;
        return if valid {
            Ok(Principal::Admin)
        } else {
            Err(ApiError::unauthorized())
        };
    }
    if let Some(token) = session_cookie(headers) {
        let hash = Sha256::digest(token.as_bytes()).to_hex();
        let valid = state.db.call(move |conn| Ok(session_valid(conn, &hash)?)).await?;
        if !valid {
            return Err(ApiError::unauthorized());
        }
        let safe = matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
        if !safe && headers.get(ADMIN_HEADER).and_then(|v| v.to_str().ok()) != Some("1") {
            return Err(ApiError::forbidden("en-tête X-SaveSync-Admin manquant"));
        }
        return Ok(Principal::Admin);
    }
    Err(ApiError::unauthorized())
}

/// Revérifié sans rien écrire (pas de `last_seen`) : une connexion longue ne doit pas réveiller les disques.
#[derive(Debug, Clone)]
pub enum Credential {
    Device(DeviceId),
    AdminKey(String),
    AdminSession(String),
}

impl Credential {
    pub fn of(headers: &HeaderMap, principal: Principal) -> Self {
        match principal {
            Principal::Device(device) => Self::Device(device.id),
            Principal::Admin => {
                let key = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.split_once(' '))
                    .map(|(_, credential)| admin_key_hash(credential.trim()));
                match key {
                    Some(hash) => Self::AdminKey(hash),
                    None => Self::AdminSession(
                        session_cookie(headers)
                            .map(|token| Sha256::digest(token.as_bytes()).to_hex())
                            .unwrap_or_default(),
                    ),
                }
            }
        }
    }

    pub fn still_valid(&self, conn: &Connection) -> rusqlite::Result<bool> {
        match self {
            Self::Device(id) => conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM devices WHERE id = ?1 AND revoked_at_ms IS NULL \
                 AND token_hash IS NOT NULL)",
                [id.to_string()],
                |row| row.get(0),
            ),
            Self::AdminKey(hash) => Ok(db::get_meta(conn, meta_keys::ADMIN_KEY_HASH)?
                .is_some_and(|expected| constant_time_eq(expected.as_bytes(), hash.as_bytes()))),
            Self::AdminSession(hash) => session_valid(conn, hash),
        }
    }
}

fn lookup_device(conn: &Connection, token_hash: &str) -> rusqlite::Result<Option<DeviceAuth>> {
    let row: Option<(String, i64, Option<i64>)> = conn
        .query_row(
            "SELECT id, user_id, last_seen_at_ms FROM devices WHERE token_hash = ?1 AND revoked_at_ms IS NULL",
            [token_hash],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((id, user_id, last_seen)) = row else {
        return Ok(None);
    };
    let now = UnixMillis::now().0;
    if last_seen.is_none_or(|seen| now - seen >= LAST_SEEN_RESOLUTION_MS) {
        conn.execute(
            "UPDATE devices SET last_seen_at_ms = ?1 WHERE id = ?2",
            params![now, id],
        )?;
    }
    let Ok(id) = id.parse() else {
        return Ok(None);
    };
    Ok(Some(DeviceAuth { id, user_id }))
}

pub fn session_cookie(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == SESSION_COOKIE)
        .map(|(_, value)| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

pub fn normalize_admin_key(key: &str) -> String {
    key.chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .flat_map(char::to_uppercase)
        .collect()
}

fn admin_key_hash(key: &str) -> String {
    Sha256::digest(normalize_admin_key(key).as_bytes()).to_hex()
}

pub fn generate_admin_key() -> String {
    let mut bytes = [0u8; 20];
    getrandom::fill(&mut bytes).expect("générateur aléatoire du système");
    let chars: Vec<char> = bytes
        .iter()
        .map(|b| KEY_ALPHABET[usize::from(b & 31)] as char)
        .collect();
    chars
        .chunks(5)
        .map(|group| group.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("-")
}

pub fn ensure_admin_key(conn: &Connection, imposed: Option<&str>) -> rusqlite::Result<Option<String>> {
    if let Some(key) = imposed {
        db::set_meta(conn, meta_keys::ADMIN_KEY_HASH, &admin_key_hash(key))?;
        db::delete_meta(conn, meta_keys::ADMIN_KEY_UNTIL_FIRST_LOGIN)?;
        return Ok(None);
    }
    if db::get_meta(conn, meta_keys::ADMIN_KEY_HASH)?.is_none() {
        return reset_admin_key(conn).map(Some);
    }
    db::get_meta(conn, meta_keys::ADMIN_KEY_UNTIL_FIRST_LOGIN)
}

pub fn reset_admin_key(conn: &Connection) -> rusqlite::Result<String> {
    let key = generate_admin_key();
    db::set_meta(conn, meta_keys::ADMIN_KEY_HASH, &admin_key_hash(&key))?;
    db::set_meta(conn, meta_keys::ADMIN_KEY_UNTIL_FIRST_LOGIN, &key)?;
    conn.execute("DELETE FROM admin_sessions", [])?;
    Ok(key)
}

pub fn verify_admin_key(conn: &Connection, candidate: &str) -> rusqlite::Result<bool> {
    let Some(expected) = db::get_meta(conn, meta_keys::ADMIN_KEY_HASH)? else {
        return Ok(false);
    };
    Ok(constant_time_eq(
        expected.as_bytes(),
        admin_key_hash(candidate).as_bytes(),
    ))
}

pub fn create_session(conn: &Connection) -> rusqlite::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("générateur aléatoire du système");
    let token = hex::encode(bytes);
    let now = UnixMillis::now().0;
    conn.execute(
        "INSERT INTO admin_sessions (token_hash, created_at_ms, expires_at_ms) VALUES (?1, ?2, ?3)",
        params![Sha256::digest(token.as_bytes()).to_hex(), now, now + SESSION_TTL_MS],
    )?;
    // La clé a servi : elle ne doit plus être réécrite dans les journaux.
    db::delete_meta(conn, meta_keys::ADMIN_KEY_UNTIL_FIRST_LOGIN)?;
    Ok(token)
}

fn session_valid(conn: &Connection, token_hash: &str) -> rusqlite::Result<bool> {
    let expires: Option<i64> = conn
        .query_row(
            "SELECT expires_at_ms FROM admin_sessions WHERE token_hash = ?1",
            [token_hash],
            |row| row.get(0),
        )
        .optional()?;
    Ok(expires.is_some_and(|expires| expires > UnixMillis::now().0))
}

pub fn delete_session(conn: &Connection, token: &str) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM admin_sessions WHERE token_hash = ?1",
        [Sha256::digest(token.as_bytes()).to_hex()],
    )?;
    Ok(())
}

pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    #[test]
    fn generated_keys() {
        let key = generate_admin_key();
        assert_eq!(key.len(), 23);
        assert_eq!(key.matches('-').count(), 3);
        assert_ne!(key, generate_admin_key());
        assert_eq!(normalize_admin_key(" abcde-fghij "), "ABCDEFGHIJ");
    }

    #[test]
    fn admin_key_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("db.sqlite")).unwrap();
        db.call_blocking(|conn| {
            let shown = ensure_admin_key(conn, None).unwrap().unwrap();
            assert_eq!(ensure_admin_key(conn, None).unwrap().as_deref(), Some(shown.as_str()));
            assert!(verify_admin_key(conn, &shown).unwrap());
            assert!(verify_admin_key(conn, &shown.to_lowercase().replace('-', " ")).unwrap());
            assert!(!verify_admin_key(conn, "mauvaise clé").unwrap());

            let token = create_session(conn).unwrap();
            let hash = Sha256::digest(token.as_bytes()).to_hex();
            assert!(session_valid(conn, &hash).unwrap());
            assert_eq!(ensure_admin_key(conn, None).unwrap(), None, "plus affichée après usage");
            delete_session(conn, &token).unwrap();
            assert!(!session_valid(conn, &hash).unwrap());

            let new_key = reset_admin_key(conn).unwrap();
            assert!(!verify_admin_key(conn, &shown).unwrap());
            assert!(verify_admin_key(conn, &new_key).unwrap());

            assert_eq!(ensure_admin_key(conn, Some("cle-imposee-123")).unwrap(), None);
            assert!(verify_admin_key(conn, "CLE IMPOSEE 123").unwrap());
            assert!(!verify_admin_key(conn, &new_key).unwrap());
        });
    }

    #[test]
    fn reads_the_session_cookie() {
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, "a=1; savesync_admin=abc ; b=2".parse().unwrap());
        assert_eq!(session_cookie(&headers).as_deref(), Some("abc"));
        assert_eq!(session_cookie(&HeaderMap::new()), None);
    }
}
