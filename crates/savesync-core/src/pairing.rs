use std::fmt;
use std::str::FromStr;

use thiserror::Error;

use crate::hash::{Sha256, Sha256Hasher};

pub const NONCE_LEN: usize = 32;
pub const VERIFICATION_CODE_DIGITS: usize = 6;
/// Repérable par les outils de détection de secrets.
pub const TOKEN_PREFIX: &str = "sst_";

const COMMIT_DOMAIN: &[u8] = b"savesync/pair/v1/commit\0";
const CODE_DOMAIN: &[u8] = b"savesync/pair/v1/code\0";
const CODE_MODULUS: u64 = 1_000_000;

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CertFingerprint(Sha256);

impl CertFingerprint {
    pub fn from_der(der: &[u8]) -> Self {
        Self(Sha256::digest(der))
    }

    pub const fn from_sha256(hash: Sha256) -> Self {
        Self(hash)
    }

    pub const fn as_sha256(&self) -> &Sha256 {
        &self.0
    }
}

impl fmt::Display for CertFingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl fmt::Debug for CertFingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CertFingerprint({})", self.0)
    }
}

impl FromStr for CertFingerprint {
    type Err = crate::hash::HashParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        text.parse().map(Self)
    }
}

serde_via_str!(CertFingerprint);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct PairingNonce([u8; NONCE_LEN]);

impl PairingNonce {
    pub const fn from_bytes(bytes: [u8; NONCE_LEN]) -> Self {
        Self(bytes)
    }

    pub fn generate() -> Result<Self, getrandom::Error> {
        let mut bytes = [0u8; NONCE_LEN];
        getrandom::fill(&mut bytes)?;
        Ok(Self(bytes))
    }

    pub const fn as_bytes(&self) -> &[u8; NONCE_LEN] {
        &self.0
    }

    /// Engagé avant de connaître le nonce du serveur : un intermédiaire n'a qu'une chance sur un million.
    pub fn commitment(&self) -> Sha256 {
        let mut hasher = Sha256Hasher::new();
        hasher.update(COMMIT_DOMAIN);
        hasher.update(&self.0);
        hasher.finalize()
    }

    pub fn matches_commitment(&self, commitment: &Sha256) -> bool {
        self.commitment() == *commitment
    }
}

impl fmt::Display for PairingNonce {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

impl fmt::Debug for PairingNonce {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PairingNonce(…)")
    }
}

impl FromStr for PairingNonce {
    type Err = PairingParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let hash: Sha256 = text.parse().map_err(|_| PairingParseError::Nonce)?;
        Ok(Self(*hash.as_bytes()))
    }
}

serde_via_str!(PairingNonce);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VerificationCode(u32);

impl VerificationCode {
    /// Empreinte vue par ce côté : un intermédiaire avec son propre certificat donne deux codes différents.
    pub fn derive(fingerprint: &CertFingerprint, client_nonce: &PairingNonce, server_nonce: &PairingNonce) -> Self {
        let mut hasher = Sha256Hasher::new();
        hasher.update(CODE_DOMAIN);
        hasher.update(fingerprint.as_sha256().as_bytes());
        hasher.update(client_nonce.as_bytes());
        hasher.update(server_nonce.as_bytes());
        let digest = hasher.finalize();
        let mut head = [0u8; 8];
        head.copy_from_slice(&digest.as_bytes()[..8]);
        Self((u64::from_be_bytes(head) % CODE_MODULUS) as u32)
    }

    pub const fn value(self) -> u32 {
        self.0
    }

    pub fn grouped(self) -> String {
        let digits = self.to_string();
        format!("{} {}", &digits[..3], &digits[3..])
    }
}

impl fmt::Display for VerificationCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:06}", self.0)
    }
}

impl FromStr for VerificationCode {
    type Err = PairingParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let digits: String = text.chars().filter(|c| *c != ' ').collect();
        if digits.len() != VERIFICATION_CODE_DIGITS || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(PairingParseError::Code);
        }
        digits.parse().map(Self).map_err(|_| PairingParseError::Code)
    }
}

serde_via_str!(VerificationCode);

/// Pas de `Display` et `Debug` masqué : le jeton ne doit pas finir dans un journal.
#[derive(Clone, PartialEq, Eq)]
pub struct DeviceToken(String);

impl DeviceToken {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(format!("{TOKEN_PREFIX}{}", hex::encode(bytes)))
    }

    pub fn generate() -> Result<Self, getrandom::Error> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes)?;
        Ok(Self::from_bytes(bytes))
    }

    pub fn expose_secret(&self) -> &str {
        &self.0
    }

    pub fn hash(&self) -> Sha256 {
        Sha256::digest(self.0.as_bytes())
    }
}

impl fmt::Debug for DeviceToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DeviceToken({TOKEN_PREFIX}…)")
    }
}

impl FromStr for DeviceToken {
    type Err = PairingParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let hex_part = text.strip_prefix(TOKEN_PREFIX).ok_or(PairingParseError::Token)?;
        let bytes: Sha256 = hex_part.parse().map_err(|_| PairingParseError::Token)?;
        Ok(Self::from_bytes(*bytes.as_bytes()))
    }
}

impl serde::Serialize for DeviceToken {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> serde::Deserialize<'de> for DeviceToken {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <String as serde::Deserialize>::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PairingParseError {
    #[error("nonce d'appairage invalide")]
    Nonce,
    #[error("code de vérification invalide (6 chiffres attendus)")]
    Code,
    #[error("jeton d'appareil invalide")]
    Token,
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLIENT: PairingNonce = PairingNonce::from_bytes([1; NONCE_LEN]);
    const SERVER: PairingNonce = PairingNonce::from_bytes([2; NONCE_LEN]);

    fn fingerprint() -> CertFingerprint {
        CertFingerprint::from_der(b"certificat de test")
    }

    /// L'app et le serveur doivent calculer exactement ces valeurs (recalculées avec Python `hashlib`).
    #[test]
    fn reference_vectors() {
        assert_eq!(
            CLIENT.commitment().to_hex(),
            "5be7578970208bb6fd93e7f74f823bb8f860df2743c2de6f0b06dc2dcbfe7634"
        );
        assert_eq!(
            VerificationCode::derive(&fingerprint(), &CLIENT, &SERVER).to_string(),
            "921513"
        );
    }

    #[test]
    fn commitment_binds_the_nonce() {
        assert!(CLIENT.matches_commitment(&CLIENT.commitment()));
        assert!(!SERVER.matches_commitment(&CLIENT.commitment()));
        assert_ne!(CLIENT.commitment(), Sha256::digest(CLIENT.as_bytes()));
    }

    #[test]
    fn a_different_certificate_gives_a_different_code() {
        let genuine = VerificationCode::derive(&fingerprint(), &CLIENT, &SERVER);
        let impostor = VerificationCode::derive(&CertFingerprint::from_der(b"faux"), &CLIENT, &SERVER);
        assert_ne!(genuine, impostor);
        assert_ne!(genuine, VerificationCode::derive(&fingerprint(), &SERVER, &CLIENT));
        assert!(genuine.value() < 1_000_000);
    }

    #[test]
    fn codes_keep_leading_zeros() {
        let code = VerificationCode(4_821);
        assert_eq!(code.to_string(), "004821");
        assert_eq!(code.grouped(), "004 821");
        assert_eq!("004 821".parse::<VerificationCode>(), Ok(code));
        assert_eq!(serde_json::to_string(&code).unwrap(), "\"004821\"");
        for bad in ["4821", "1234567", "12a456", ""] {
            assert_eq!(bad.parse::<VerificationCode>(), Err(PairingParseError::Code), "{bad}");
        }
    }

    #[test]
    fn nonces_round_trip_and_stay_out_of_logs() {
        let nonce = PairingNonce::generate().unwrap();
        assert_ne!(nonce, PairingNonce::generate().unwrap());
        assert_eq!(nonce.to_string().parse::<PairingNonce>(), Ok(nonce));
        assert_eq!(format!("{nonce:?}"), "PairingNonce(…)");
        let json = serde_json::to_string(&SERVER).unwrap();
        assert_eq!(json, format!("\"{}\"", "02".repeat(32)));
    }

    #[test]
    fn tokens() {
        let token = DeviceToken::from_bytes([0xab; 32]);
        let text = token.expose_secret().to_owned();
        assert_eq!(text, format!("sst_{}", "ab".repeat(32)));
        assert_eq!(text.parse::<DeviceToken>(), Ok(token.clone()));
        assert_eq!(token.hash(), Sha256::digest(text.as_bytes()));
        assert!(!format!("{token:?}").contains("abab"));
        for bad in ["ab".repeat(32), format!("sst_{}", "AB".repeat(32)), "sst_".into()] {
            assert_eq!(bad.parse::<DeviceToken>(), Err(PairingParseError::Token));
        }
        let generated = DeviceToken::generate().unwrap();
        assert_ne!(generated, DeviceToken::generate().unwrap());
        let json = serde_json::to_string(&token).unwrap();
        assert_eq!(serde_json::from_str::<DeviceToken>(&json).unwrap(), token);
    }

    #[test]
    fn fingerprint_text_form() {
        let fp = fingerprint();
        assert_eq!(fp.to_string().parse::<CertFingerprint>(), Ok(fp));
        assert_eq!(fp.as_sha256(), &Sha256::digest(b"certificat de test"));
    }
}
