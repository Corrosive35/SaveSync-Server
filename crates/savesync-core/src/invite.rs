use std::fmt;
use std::str::FromStr;

use hmac::{Hmac, KeyInit, Mac};
use subtle::ConstantTimeEq;
use thiserror::Error;

use crate::hash::{SHA256_LEN, Sha256};
use crate::ids::{DeviceId, ServerId};
use crate::pairing::{CertFingerprint, PairingNonce};

pub const CODE_LEN: usize = 10;
/// Le code circule en clair vers le serveur présumé : chaque essai hors ligne doit coûter cher.
pub const KDF_ITERATIONS: u32 = 65_536;
pub const INVITE_TTL_MS: i64 = 24 * 3600 * 1000;
pub const LINK_PREFIX: &str = "savesync://invite";
pub const MAX_SERVER_LEN: usize = 255;

/// Base32 de Crockford : ni I, L, O ni U ; à la saisie, O vaut 0, I et L valent 1.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

const KEY_DOMAIN: &[u8] = b"savesync/invite/v1/key\0";
const CLIENT_DOMAIN: &[u8] = b"savesync/invite/v1/client\0";
const SERVER_DOMAIN: &[u8] = b"savesync/invite/v1/server\0";

/// Pas de `Debug` lisible : le code ne doit pas finir dans un journal.
#[derive(Clone, PartialEq, Eq)]
pub struct InviteCode(String);

impl InviteCode {
    pub fn generate() -> Result<Self, getrandom::Error> {
        let mut bytes = [0u8; CODE_LEN];
        getrandom::fill(&mut bytes)?;
        Ok(Self(
            bytes.iter().map(|b| ALPHABET[usize::from(b & 31)] as char).collect(),
        ))
    }

    pub fn expose_secret(&self) -> &str {
        &self.0
    }

    pub fn grouped(&self) -> String {
        format!("{}-{}", &self.0[..CODE_LEN / 2], &self.0[CODE_LEN / 2..])
    }

    /// Lente exprès : c'est elle qui rend vaine la recherche du code à partir d'une preuve interceptée.
    pub fn derive_key(&self, server: &ServerId) -> InviteKey {
        let mut salt = Vec::with_capacity(KEY_DOMAIN.len() + 16);
        salt.extend_from_slice(KEY_DOMAIN);
        salt.extend_from_slice(server.as_uuid().as_bytes());
        InviteKey(pbkdf2_sha256(self.0.as_bytes(), &salt, KDF_ITERATIONS))
    }
}

impl fmt::Debug for InviteCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("InviteCode(…)")
    }
}

impl FromStr for InviteCode {
    type Err = InviteParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut code = String::with_capacity(CODE_LEN);
        for c in text.chars().filter(|c| !c.is_whitespace() && *c != '-') {
            let c = match c.to_ascii_uppercase() {
                'O' => '0',
                'I' | 'L' => '1',
                other => other,
            };
            if !c.is_ascii() || !ALPHABET.contains(&(c as u8)) {
                return Err(InviteParseError::Code);
            }
            code.push(c);
        }
        if code.len() != CODE_LEN {
            return Err(InviteParseError::Code);
        }
        Ok(Self(code))
    }
}

/// Seul le serveur la garde, jamais le code lui-même.
#[derive(Clone, PartialEq, Eq)]
pub struct InviteKey([u8; SHA256_LEN]);

impl InviteKey {
    pub const fn from_bytes(bytes: [u8; SHA256_LEN]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; SHA256_LEN] {
        &self.0
    }

    /// Liée à l'empreinte vue par l'app : un faux serveur ne peut pas la rejouer auprès du vrai.
    pub fn client_proof(&self, fingerprint: &CertFingerprint, client_nonce: &PairingNonce) -> Sha256 {
        hmac_sha256(
            &self.0,
            &[
                CLIENT_DOMAIN,
                fingerprint.as_sha256().as_bytes(),
                client_nonce.as_bytes(),
            ],
        )
    }

    /// Prouve à l'app que ce serveur connaît le code : un faux serveur ne peut pas la calculer.
    pub fn server_proof(
        &self,
        fingerprint: &CertFingerprint,
        client_nonce: &PairingNonce,
        device: &DeviceId,
    ) -> Sha256 {
        hmac_sha256(
            &self.0,
            &[
                SERVER_DOMAIN,
                fingerprint.as_sha256().as_bytes(),
                client_nonce.as_bytes(),
                device.as_uuid().as_bytes(),
            ],
        )
    }
}

impl fmt::Debug for InviteKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("InviteKey(…)")
    }
}

pub fn proofs_match(a: &Sha256, b: &Sha256) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

/// `server` est l'adresse vue par l'administration (`tower:7420`) ; sans elle, l'app cherche le serveur sur le
/// réseau et ne garde que celui qui présente l'empreinte du lien.
#[derive(Clone, PartialEq, Eq)]
pub struct InviteLink {
    pub server: Option<String>,
    pub fingerprint: CertFingerprint,
    pub code: InviteCode,
}

impl InviteLink {
    pub fn valid_server(text: &str) -> bool {
        !text.is_empty()
            && text.len() <= MAX_SERVER_LEN
            && text
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':' | b'[' | b']'))
    }
}

impl fmt::Debug for InviteLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InviteLink")
            .field("server", &self.server)
            .field("fingerprint", &self.fingerprint)
            .finish_non_exhaustive()
    }
}

impl fmt::Display for InviteLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(LINK_PREFIX)?;
        f.write_str("?")?;
        if let Some(server) = &self.server {
            write!(f, "server={server}&")?;
        }
        write!(f, "fp={}&code={}", self.fingerprint, self.code.0)
    }
}

impl FromStr for InviteLink {
    type Err = InviteParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let text = text.trim().trim_matches(|c| matches!(c, '"' | '\'' | '<' | '>'));
        let prefix = text.get(..LINK_PREFIX.len()).ok_or(InviteParseError::Link)?;
        if !prefix.eq_ignore_ascii_case(LINK_PREFIX) {
            return Err(InviteParseError::Link);
        }
        let rest = &text[LINK_PREFIX.len()..];
        let rest = rest.strip_prefix('/').unwrap_or(rest);
        let query = rest.strip_prefix('?').ok_or(InviteParseError::Link)?;
        let query = query.split('#').next().unwrap_or_default();
        let (mut server, mut fingerprint, mut code) = (None, None, None);
        for pair in query.split('&').filter(|p| !p.is_empty()) {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            let value = percent_decode(value).ok_or(InviteParseError::Link)?;
            match name {
                "server" if !value.is_empty() => {
                    if !Self::valid_server(&value) {
                        return Err(InviteParseError::Server);
                    }
                    server = Some(value);
                }
                "fp" => {
                    fingerprint = Some(
                        value
                            .to_ascii_lowercase()
                            .parse()
                            .map_err(|_| InviteParseError::Fingerprint)?,
                    );
                }
                "code" => code = Some(value.parse()?),
                _ => {}
            }
        }
        Ok(Self {
            server,
            fingerprint: fingerprint.ok_or(InviteParseError::Fingerprint)?,
            code: code.ok_or(InviteParseError::Code)?,
        })
    }
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum InviteParseError {
    #[error("code d'invitation invalide ({CODE_LEN} lettres et chiffres attendus)")]
    Code,
    #[error("lien d'invitation invalide")]
    Link,
    #[error("adresse du serveur invalide dans le lien d'invitation")]
    Server,
    #[error("empreinte du certificat invalide dans le lien d'invitation")]
    Fingerprint,
}

type HmacSha256 = Hmac<sha2::Sha256>;

fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> Sha256 {
    let mut mac = <HmacSha256 as KeyInit>::new_from_slice(key).expect("HMAC accepte une clé de toute longueur");
    for part in parts {
        mac.update(part);
    }
    Sha256::from_bytes(mac.finalize().into_bytes().into())
}

fn pbkdf2_sha256(password: &[u8], salt: &[u8], iterations: u32) -> [u8; SHA256_LEN] {
    let mut out = [0u8; SHA256_LEN];
    pbkdf2::pbkdf2_hmac::<sha2::Sha256>(password, salt, iterations, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> ServerId {
        "6f1c3c4e-1f43-4a6b-9a54-1f0b8a2f6c11".parse().unwrap()
    }

    fn code() -> InviteCode {
        "7K3QD-M9XAB".parse().unwrap()
    }

    #[test]
    fn primitives_match_the_rfc_vectors() {
        // RFC 4231, cas 1 et 2.
        assert_eq!(
            hmac_sha256(&[0x0b; 20], &[b"Hi There"]).to_hex(),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        assert_eq!(
            hmac_sha256(b"Jefe", &[b"what do ya want ", b"for nothing?"]).to_hex(),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        assert_eq!(
            hmac_sha256(
                &[0xaa; 131],
                &[b"Test Using Larger Than Block-Size Key - Hash Key First"]
            )
            .to_hex(),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
        assert_eq!(
            hex::encode(pbkdf2_sha256(b"password", b"salt", 1)),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );
        assert_eq!(
            hex::encode(pbkdf2_sha256(b"password", b"salt", 4096)),
            "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a"
        );
    }

    /// L'app et le serveur doivent calculer exactement ces valeurs (recalculées avec Python `hashlib` et `hmac`).
    #[test]
    fn reference_vectors() {
        let key = code().derive_key(&server());
        assert_eq!(
            hex::encode(key.as_bytes()),
            "ef1f337567f80472411506ae7ef3585971f59069e139e21fe551dfee971118ec"
        );
        let fingerprint = CertFingerprint::from_der(b"certificat de test");
        let nonce = PairingNonce::from_bytes([1; 32]);
        let device: DeviceId = "0b5e2f3a-6c1d-4e8f-9a7b-2c3d4e5f6a7b".parse().unwrap();
        assert_eq!(
            key.client_proof(&fingerprint, &nonce).to_hex(),
            "63129c61b5d1ca115034b086371143516e7932a3ac81371760d2242a075ed04b"
        );
        assert_eq!(
            key.server_proof(&fingerprint, &nonce, &device).to_hex(),
            "84a53256a2e303460e026d6e4a1386f2872f466c9a6cf66a8a0f8e4a15374695"
        );
    }

    #[test]
    fn codes_are_tolerant_and_stay_out_of_logs() {
        let canonical = code();
        assert_eq!(canonical.expose_secret(), "7K3QDM9XAB");
        assert_eq!(canonical.grouped(), "7K3QD-M9XAB");
        for typed in ["7k3qd m9xab", " 7K3QDM9XAB ", "7K3QD-M9XAB", "7k3-qdm-9xab"] {
            assert_eq!(typed.parse::<InviteCode>(), Ok(canonical.clone()), "{typed}");
        }
        assert_eq!(
            "O1LIO-00000".parse::<InviteCode>().unwrap().expose_secret(),
            "0111000000"
        );
        for bad in ["", "7K3QD", "7K3QD-M9XABC", "7K3QD-M9XAU", "7K3QD-M9XA!", "ÉK3QD-M9XAB"] {
            assert_eq!(bad.parse::<InviteCode>(), Err(InviteParseError::Code), "{bad}");
        }
        assert_eq!(format!("{canonical:?}"), "InviteCode(…)");
        assert!(!format!("{:?}", canonical.derive_key(&server())).contains('7'));
        let generated = InviteCode::generate().unwrap();
        assert_eq!(generated.expose_secret().len(), CODE_LEN);
        assert_eq!(generated.expose_secret().parse::<InviteCode>(), Ok(generated.clone()));
        assert_ne!(generated, InviteCode::generate().unwrap());
    }

    #[test]
    fn proofs_depend_on_everything() {
        let key = code().derive_key(&server());
        let other_server = code().derive_key(&ServerId::generate());
        let other_code = "7K3QD-M9XAC".parse::<InviteCode>().unwrap().derive_key(&server());
        assert_ne!(key, other_server);
        assert_ne!(key, other_code);
        let genuine = CertFingerprint::from_der(b"vrai");
        let impostor = CertFingerprint::from_der(b"faux");
        let nonce = PairingNonce::from_bytes([7; 32]);
        let proof = key.client_proof(&genuine, &nonce);
        assert!(proofs_match(&proof, &key.client_proof(&genuine, &nonce)));
        assert!(!proofs_match(&proof, &key.client_proof(&impostor, &nonce)));
        assert!(!proofs_match(&proof, &other_code.client_proof(&genuine, &nonce)));
        assert!(!proofs_match(
            &proof,
            &key.client_proof(&genuine, &PairingNonce::from_bytes([8; 32]))
        ));
        let device = DeviceId::generate();
        assert!(!proofs_match(&proof, &key.server_proof(&genuine, &nonce, &device)));
        assert!(!proofs_match(
            &key.server_proof(&genuine, &nonce, &device),
            &key.server_proof(&genuine, &nonce, &DeviceId::generate())
        ));
    }

    #[test]
    fn links_round_trip_and_tolerate_copies() {
        let fingerprint = CertFingerprint::from_der(b"certificat de test");
        let link = InviteLink {
            server: Some("tower:7420".into()),
            fingerprint,
            code: code(),
        };
        let text = link.to_string();
        assert_eq!(
            text,
            format!("savesync://invite?server=tower:7420&fp={fingerprint}&code=7K3QDM9XAB")
        );
        assert_eq!(text.parse::<InviteLink>(), Ok(link.clone()));
        let pasted = format!(
            "  <SAVESYNC://invite/?code=7k3qd-m9xab&fp={}&server=tower%3A7420&v=2#x>  ",
            fingerprint.to_string().to_uppercase()
        );
        assert_eq!(pasted.parse::<InviteLink>(), Ok(link));
        let ipv6 = InviteLink {
            server: Some("[fd00::20]:7420".into()),
            fingerprint,
            code: code(),
        };
        assert_eq!(ipv6.to_string().parse::<InviteLink>(), Ok(ipv6));
        let without_server = format!("savesync://invite?fp={fingerprint}&code=7K3QDM9XAB");
        assert_eq!(without_server.parse::<InviteLink>().unwrap().server, None);
        assert!(!format!("{:?}", without_server.parse::<InviteLink>().unwrap()).contains("7K3Q"));

        let fp = fingerprint.to_string();
        let cases = [
            ("https://tower/invite?fp=x".to_owned(), InviteParseError::Link),
            ("savesync://invite".to_owned(), InviteParseError::Link),
            (format!("savesync://invite?fp={fp}"), InviteParseError::Code),
            (
                "savesync://invite?code=7K3QDM9XAB".to_owned(),
                InviteParseError::Fingerprint,
            ),
            (format!("savesync://invite?fp={fp}&code=123"), InviteParseError::Code),
            (
                format!("savesync://invite?server=a/b&fp={fp}&code=7K3QDM9XAB"),
                InviteParseError::Server,
            ),
            (
                format!("savesync://invite?server=%ZZ&fp={fp}&code=7K3QDM9XAB"),
                InviteParseError::Link,
            ),
        ];
        for (text, error) in cases {
            assert_eq!(text.parse::<InviteLink>(), Err(error), "{text}");
        }
        assert!(InviteLink::valid_server("192.168.1.20:7420"));
        assert!(!InviteLink::valid_server(""));
        assert!(!InviteLink::valid_server("tower 2"));
        assert!(!InviteLink::valid_server(&"a".repeat(MAX_SERVER_LEN + 1)));
    }
}
