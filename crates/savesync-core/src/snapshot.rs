use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::game_key::GameKey;
use crate::hash::Sha256;
use crate::ids::{DeviceId, SnapshotId};
use crate::logical_path::LogicalPath;
use crate::time::UnixMillis;

pub const MANIFEST_FORMAT_VERSION: u32 = 1;
pub const MAX_ENTRIES: usize = 100_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub path: LogicalPath,
    pub sha256: Sha256,
    pub size: u64,
    pub mtime_ms: UnixMillis,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotReason {
    Auto,
    Manual,
    Conflict,
    PreRestore,
    #[serde(other)]
    Unknown,
}

/// L'ordre des champs fait partie de la forme canonique hachée : ne pas le changer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotManifest {
    pub format_version: u32,
    pub id: SnapshotId,
    pub game: GameKey,
    /// Seul ordre qui fait foi : les dates ne servent qu'à l'affichage.
    pub seq: u64,
    pub parent: Option<SnapshotId>,
    pub device: DeviceId,
    pub created_at_ms: UnixMillis,
    pub captured_at_ms: UnixMillis,
    pub reason: SnapshotReason,
    pub entries: Vec<Entry>,
}

impl SnapshotManifest {
    pub fn canonicalize(&mut self) {
        sort_entries(&mut self.entries);
    }

    pub fn validate(&self) -> Result<(), ManifestError> {
        if self.format_version == 0 || self.format_version > MANIFEST_FORMAT_VERSION {
            return Err(ManifestError::UnsupportedFormatVersion(self.format_version));
        }
        if self.reason == SnapshotReason::Unknown {
            return Err(ManifestError::UnknownReason);
        }
        if self.seq == 0 {
            return Err(ManifestError::InvalidSeq);
        }
        if self.parent == Some(self.id) {
            return Err(ManifestError::SelfParent);
        }
        validate_entries(&self.entries)?;
        if !self.entries.windows(2).all(|pair| pair[0].path < pair[1].path) {
            return Err(ManifestError::NotSorted);
        }
        Ok(())
    }

    pub fn to_canonical_json(&self) -> Result<Vec<u8>, ManifestError> {
        self.validate()?;
        if self.format_version != MANIFEST_FORMAT_VERSION {
            return Err(ManifestError::UnsupportedFormatVersion(self.format_version));
        }
        serde_json::to_vec(self).map_err(|e| ManifestError::Json(e.to_string()))
    }

    pub fn hash(&self) -> Result<Sha256, ManifestError> {
        Ok(Sha256::digest(self.to_canonical_json()?))
    }

    /// Une version de format plus récente est refusée avant toute autre analyse.
    pub fn from_json(bytes: &[u8]) -> Result<Self, ManifestError> {
        #[derive(Deserialize)]
        struct Probe {
            format_version: u32,
        }
        let probe: Probe = serde_json::from_slice(bytes).map_err(|e| ManifestError::Json(e.to_string()))?;
        if probe.format_version == 0 || probe.format_version > MANIFEST_FORMAT_VERSION {
            return Err(ManifestError::UnsupportedFormatVersion(probe.format_version));
        }
        let manifest: Self = serde_json::from_slice(bytes).map_err(|e| ManifestError::Json(e.to_string()))?;
        manifest.validate()?;
        Ok(manifest)
    }

    pub fn from_canonical_json(bytes: &[u8]) -> Result<Self, ManifestError> {
        let manifest = Self::from_json(bytes)?;
        if manifest.to_canonical_json()? != bytes {
            return Err(ManifestError::NotCanonical);
        }
        Ok(manifest)
    }

    pub fn file_count(&self) -> usize {
        self.entries.len()
    }

    pub fn total_size(&self) -> u64 {
        self.entries
            .iter()
            .fold(0u64, |total, entry| total.saturating_add(entry.size))
    }
}

pub fn sort_entries(entries: &mut [Entry]) {
    entries.sort_by(|a, b| a.path.cmp(&b.path));
}

/// Les collisions de casse ne sont pas des erreurs : une save Linux peut avoir `Save.dat` et `save.dat`.
pub fn validate_entries(entries: &[Entry]) -> Result<(), ManifestError> {
    if entries.len() > MAX_ENTRIES {
        return Err(ManifestError::TooManyEntries(entries.len()));
    }
    let mut seen = HashSet::with_capacity(entries.len());
    for entry in entries {
        if !seen.insert(entry.path.as_str()) {
            return Err(ManifestError::DuplicatePath(entry.path.to_string()));
        }
    }
    for entry in entries {
        if let Some(file) = entry.path.parent_dirs().find(|dir| seen.contains(dir)) {
            return Err(ManifestError::FileDirConflict {
                file: file.into(),
                child: entry.path.to_string(),
            });
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ManifestError {
    #[error("format de manifeste {0} non pris en charge")]
    UnsupportedFormatVersion(u32),
    #[error("trop de fichiers dans le snapshot ({0})")]
    TooManyEntries(usize),
    #[error("fichier en double : {0}")]
    DuplicatePath(String),
    #[error("{file} est à la fois un fichier et le dossier de {child}")]
    FileDirConflict { file: String, child: String },
    #[error("entrées non triées")]
    NotSorted,
    #[error("motif de snapshot inconnu")]
    UnknownReason,
    #[error("numéro de version nul")]
    InvalidSeq,
    #[error("snapshot parent de lui-même")]
    SelfParent,
    #[error("manifeste non canonique")]
    NotCanonical,
    #[error("manifeste illisible : {0}")]
    Json(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, content: &[u8], mtime: i64) -> Entry {
        Entry {
            path: LogicalPath::parse(path).unwrap(),
            sha256: Sha256::digest(content),
            size: content.len() as u64,
            mtime_ms: UnixMillis(mtime),
        }
    }

    fn sample() -> SnapshotManifest {
        SnapshotManifest {
            format_version: MANIFEST_FORMAT_VERSION,
            id: "019ad2a4-6c00-7000-8000-000000000002".parse().unwrap(),
            game: "steam:504230".parse().unwrap(),
            seq: 2,
            parent: Some("019ad2a4-6c00-7000-8000-000000000001".parse().unwrap()),
            device: "6f1c3c4e-1f43-4a6b-9a54-1f0b8a2f6c11".parse().unwrap(),
            created_at_ms: UnixMillis(1_764_424_800_000),
            captured_at_ms: UnixMillis(1_764_424_790_000),
            reason: SnapshotReason::Auto,
            entries: vec![
                entry(
                    "<winLocalAppData>/Celeste/Saves/settings.celeste",
                    b"settings",
                    1_764_424_000_000,
                ),
                entry(
                    "<winLocalAppData>/Celeste/Saves/0.celeste",
                    b"slot 0",
                    1_764_424_700_000,
                ),
                entry("<winDocuments>/Mes jeux/Célèste.txt", b"", 0),
            ],
        }
    }

    /// Vecteur de référence du format v1 : si ce test casse, le format stocké a changé.
    const GOLDEN_JSON: &str = concat!(
        r#"{"format_version":1,"id":"019ad2a4-6c00-7000-8000-000000000002","game":"steam:504230","seq":2,"#,
        r#""parent":"019ad2a4-6c00-7000-8000-000000000001","device":"6f1c3c4e-1f43-4a6b-9a54-1f0b8a2f6c11","#,
        r#""created_at_ms":1764424800000,"captured_at_ms":1764424790000,"reason":"auto","entries":["#,
        r#"{"path":"<winDocuments>/Mes jeux/Célèste.txt","#,
        r#""sha256":"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855","size":0,"mtime_ms":0},"#,
        r#"{"path":"<winLocalAppData>/Celeste/Saves/0.celeste","#,
        r#""sha256":"60a62d25167628aa984e27007845288ba7a4ccaee5e3197acef740707db613ae","size":6,"#,
        r#""mtime_ms":1764424700000},"#,
        r#"{"path":"<winLocalAppData>/Celeste/Saves/settings.celeste","#,
        r#""sha256":"cde0fb0dec1400c54a0f7e7eafa73624c53e4da258bbd34b3380a0defeba95c1","size":8,"#,
        r#""mtime_ms":1764424000000}]}"#
    );
    const GOLDEN_HASH: &str = "7387a439fa70cee2c850f32c047c2496396d8961807215654ae2d0617170e34e";

    #[test]
    fn canonical_json_is_stable() {
        let mut manifest = sample();
        assert_eq!(manifest.to_canonical_json(), Err(ManifestError::NotSorted));
        manifest.canonicalize();
        let json = String::from_utf8(manifest.to_canonical_json().unwrap()).unwrap();
        assert_eq!(json, GOLDEN_JSON);
        assert_eq!(manifest.hash().unwrap().to_hex(), GOLDEN_HASH);
        assert_eq!(manifest.hash().unwrap(), Sha256::digest(json.as_bytes()));
    }

    #[test]
    fn canonical_round_trip() {
        let mut manifest = sample();
        manifest.canonicalize();
        let bytes = manifest.to_canonical_json().unwrap();
        assert_eq!(SnapshotManifest::from_canonical_json(&bytes).unwrap(), manifest);
        let pretty = serde_json::to_vec_pretty(&manifest).unwrap();
        assert_eq!(SnapshotManifest::from_json(&pretty).unwrap(), manifest);
        assert_eq!(
            SnapshotManifest::from_canonical_json(&pretty),
            Err(ManifestError::NotCanonical)
        );
        assert_eq!(manifest.file_count(), 3);
        assert_eq!(manifest.total_size(), 14);
    }

    #[test]
    fn refuses_invalid_manifests() {
        let mut manifest = sample();
        manifest.canonicalize();

        let mut duplicate = manifest.clone();
        duplicate.entries.push(duplicate.entries[2].clone());
        assert!(matches!(duplicate.validate(), Err(ManifestError::DuplicatePath(_))));

        let mut file_and_dir = manifest.clone();
        file_and_dir
            .entries
            .push(entry("<winLocalAppData>/Celeste/Saves/0.celeste/x", b"", 0));
        file_and_dir.canonicalize();
        assert_eq!(
            file_and_dir.validate(),
            Err(ManifestError::FileDirConflict {
                file: "<winLocalAppData>/Celeste/Saves/0.celeste".into(),
                child: "<winLocalAppData>/Celeste/Saves/0.celeste/x".into(),
            })
        );

        let mut zero = manifest.clone();
        zero.seq = 0;
        assert_eq!(zero.validate(), Err(ManifestError::InvalidSeq));

        let mut own_parent = manifest.clone();
        own_parent.parent = Some(own_parent.id);
        assert_eq!(own_parent.validate(), Err(ManifestError::SelfParent));

        let mut unknown = manifest.clone();
        unknown.reason = SnapshotReason::Unknown;
        assert_eq!(unknown.to_canonical_json(), Err(ManifestError::UnknownReason));
    }

    #[test]
    fn reads_versions_and_reasons_carefully() {
        let future = br#"{"format_version":2,"something":"new"}"#;
        assert_eq!(
            SnapshotManifest::from_json(future),
            Err(ManifestError::UnsupportedFormatVersion(2))
        );
        let zero = br#"{"format_version":0}"#;
        assert_eq!(
            SnapshotManifest::from_json(zero),
            Err(ManifestError::UnsupportedFormatVersion(0))
        );

        let reason: SnapshotReason = serde_json::from_str("\"a_future_reason\"").unwrap();
        assert_eq!(reason, SnapshotReason::Unknown);
        assert_eq!(
            serde_json::to_string(&SnapshotReason::PreRestore).unwrap(),
            "\"pre_restore\""
        );

        let mut manifest = sample();
        manifest.canonicalize();
        let text = String::from_utf8(manifest.to_canonical_json().unwrap()).unwrap();
        let tampered = text.replace("\"auto\"", "\"a_future_reason\"");
        assert_eq!(
            SnapshotManifest::from_json(tampered.as_bytes()),
            Err(ManifestError::UnknownReason)
        );
        let traversal = text.replace("Mes jeux", "..");
        assert!(matches!(
            SnapshotManifest::from_json(traversal.as_bytes()),
            Err(ManifestError::Json(_))
        ));
    }

    #[test]
    fn entry_limits() {
        let entries: Vec<Entry> = (0..=MAX_ENTRIES)
            .map(|i| entry(&format!("<home>/f{i}"), b"", 0))
            .collect();
        assert_eq!(
            validate_entries(&entries),
            Err(ManifestError::TooManyEntries(MAX_ENTRIES + 1))
        );
        assert_eq!(validate_entries(&entries[..10]), Ok(()));
    }
}
