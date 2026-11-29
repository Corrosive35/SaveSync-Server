use std::fmt;
use std::io;
use std::str::FromStr;

use sha2::Digest as _;
use thiserror::Error;

pub const SHA256_LEN: usize = 32;

/// Hexadécimal minuscule seulement : une empreinte n'a qu'une écriture, vérifiable avec `sha256sum`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Sha256([u8; SHA256_LEN]);

impl Sha256 {
    pub const fn from_bytes(bytes: [u8; SHA256_LEN]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; SHA256_LEN] {
        &self.0
    }

    pub fn digest(data: impl AsRef<[u8]>) -> Self {
        let mut hasher = Sha256Hasher::new();
        hasher.update(data.as_ref());
        hasher.finalize()
    }

    pub fn digest_reader(mut reader: impl io::Read) -> io::Result<(Self, u64)> {
        let mut hasher = Sha256Hasher::new();
        io::copy(&mut reader, &mut hasher)?;
        let size = hasher.bytes_hashed();
        Ok((hasher.finalize(), size))
    }

    pub fn to_hex(&self) -> String {
        hex::encode(self.0)
    }
}

impl fmt::Display for Sha256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for Sha256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sha256({})", self.to_hex())
    }
}

impl FromStr for Sha256 {
    type Err = HashParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.len() != SHA256_LEN * 2 {
            return Err(HashParseError::Length(text.len()));
        }
        if !text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
            return Err(HashParseError::NotLowerHex);
        }
        let mut bytes = [0u8; SHA256_LEN];
        hex::decode_to_slice(text, &mut bytes).map_err(|_| HashParseError::NotLowerHex)?;
        Ok(Self(bytes))
    }
}

serde_via_str!(Sha256);

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum HashParseError {
    #[error("empreinte SHA-256 : 64 caractères hexadécimaux attendus, {0} reçus")]
    Length(usize),
    #[error("empreinte SHA-256 : seuls les caractères 0-9 et a-f (minuscules) sont acceptés")]
    NotLowerHex,
}

#[derive(Clone, Default)]
pub struct Sha256Hasher {
    inner: sha2::Sha256,
    bytes: u64,
}

impl Sha256Hasher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn update(&mut self, data: &[u8]) {
        self.inner.update(data);
        self.bytes += data.len() as u64;
    }

    pub fn bytes_hashed(&self) -> u64 {
        self.bytes
    }

    pub fn finalize(self) -> Sha256 {
        Sha256(self.inner.finalize().into())
    }
}

impl io::Write for Sha256Hasher {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.update(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl fmt::Debug for Sha256Hasher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sha256Hasher")
            .field("bytes_hashed", &self.bytes)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn known_vectors() {
        assert_eq!(Sha256::digest(b"").to_hex(), EMPTY);
        assert_eq!(Sha256::digest(b"abc").to_hex(), ABC);
    }

    #[test]
    fn streaming_matches_one_shot() {
        let data = vec![7u8; 200_000];
        let mut hasher = Sha256Hasher::new();
        for chunk in data.chunks(4096) {
            hasher.update(chunk);
        }
        assert_eq!(hasher.bytes_hashed(), 200_000);
        assert_eq!(hasher.finalize(), Sha256::digest(&data));

        let (digest, size) = Sha256::digest_reader(&data[..]).unwrap();
        assert_eq!((digest, size), (Sha256::digest(&data), 200_000));
    }

    #[test]
    fn parse_is_strict() {
        let hash: Sha256 = ABC.parse().unwrap();
        assert_eq!(hash.to_string(), ABC);
        assert_eq!(ABC.to_uppercase().parse::<Sha256>(), Err(HashParseError::NotLowerHex));
        assert_eq!("abc".parse::<Sha256>(), Err(HashParseError::Length(3)));
        let not_hex = format!("{}g", &ABC[..63]);
        assert_eq!(not_hex.parse::<Sha256>(), Err(HashParseError::NotLowerHex));
        // 64 octets mais pas 64 caractères ASCII : refusé sans paniquer.
        let accents = "é".repeat(32);
        assert_eq!(accents.parse::<Sha256>(), Err(HashParseError::NotLowerHex));
    }

    #[test]
    fn serde_is_a_hex_string() {
        let hash = Sha256::digest(b"abc");
        let json = serde_json::to_string(&hash).unwrap();
        assert_eq!(json, format!("\"{ABC}\""));
        assert_eq!(serde_json::from_str::<Sha256>(&json).unwrap(), hash);
        assert!(serde_json::from_str::<Sha256>("\"ABC\"").is_err());
    }
}
