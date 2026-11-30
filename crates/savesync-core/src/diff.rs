use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::hash::Sha256;
use crate::ids::SnapshotId;
use crate::logical_path::LogicalPath;
use crate::snapshot::Entry;
use crate::time::UnixMillis;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Added,
    Modified,
    Removed,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileState {
    pub sha256: Sha256,
    pub size: u64,
    pub mtime_ms: UnixMillis,
}

impl From<&Entry> for FileState {
    fn from(entry: &Entry) -> Self {
        Self {
            sha256: entry.sha256,
            size: entry.size,
            mtime_ms: entry.mtime_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChange {
    pub path: LogicalPath,
    pub kind: ChangeKind,
    #[serde(default)]
    pub before: Option<FileState>,
    #[serde(default)]
    pub after: Option<FileState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotDiff {
    /// `None` : comparaison avec une version vide (première version du jeu).
    pub base: Option<SnapshotId>,
    pub target: SnapshotId,
    /// Triées par chemin ; une date de fichier changée seule n'est pas une modification.
    pub changes: Vec<FileChange>,
    pub unchanged: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffQuery {
    /// Absent : la version précédente du même jeu.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<SnapshotId>,
}

pub fn diff_entries(base: &[Entry], target: &[Entry]) -> (Vec<FileChange>, u64) {
    let before: BTreeMap<&LogicalPath, &Entry> = base.iter().map(|entry| (&entry.path, entry)).collect();
    let after: BTreeMap<&LogicalPath, &Entry> = target.iter().map(|entry| (&entry.path, entry)).collect();
    let mut changes = Vec::new();
    let mut unchanged = 0;
    for (path, old) in &before {
        match after.get(path) {
            None => changes.push(FileChange {
                path: (*path).clone(),
                kind: ChangeKind::Removed,
                before: Some(FileState::from(*old)),
                after: None,
            }),
            Some(new) if new.sha256 != old.sha256 => changes.push(FileChange {
                path: (*path).clone(),
                kind: ChangeKind::Modified,
                before: Some(FileState::from(*old)),
                after: Some(FileState::from(*new)),
            }),
            Some(_) => unchanged += 1,
        }
    }
    for (path, new) in &after {
        if !before.contains_key(path) {
            changes.push(FileChange {
                path: (*path).clone(),
                kind: ChangeKind::Added,
                before: None,
                after: Some(FileState::from(*new)),
            });
        }
    }
    changes.sort_by(|a, b| a.path.cmp(&b.path));
    (changes, unchanged)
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

    #[test]
    fn added_modified_removed() {
        let base = vec![
            entry("<home>/a", b"a", 1),
            entry("<home>/b", b"b", 1),
            entry("<home>/c", b"c", 1),
        ];
        let target = vec![
            entry("<home>/d", b"dd", 2),
            entry("<home>/b", b"b2", 2),
            entry("<home>/a", b"a", 9),
        ];
        let (changes, unchanged) = diff_entries(&base, &target);
        assert_eq!(unchanged, 1, "date seule changée : pas une modification");
        let summary: Vec<(&str, ChangeKind)> = changes.iter().map(|c| (c.path.as_str(), c.kind)).collect();
        assert_eq!(
            summary,
            vec![
                ("<home>/b", ChangeKind::Modified),
                ("<home>/c", ChangeKind::Removed),
                ("<home>/d", ChangeKind::Added),
            ]
        );
        assert_eq!(changes[0].before.as_ref().unwrap().size, 1);
        assert_eq!(changes[0].after.as_ref().unwrap().size, 2);
        assert!(changes[1].after.is_none());
        assert!(changes[2].before.is_none());
        assert_eq!(diff_entries(&base, &base), (Vec::new(), 3));
    }

    #[test]
    fn serde_shape() {
        let (changes, _) = diff_entries(&[], &[entry("<home>/x", b"x", 5)]);
        let json = serde_json::to_value(&changes[0]).unwrap();
        assert_eq!(json["kind"], "added");
        assert_eq!(json["before"], serde_json::Value::Null);
        assert_eq!(json["after"]["size"], 1);
        let future: ChangeKind = serde_json::from_str("\"renamed\"").unwrap();
        assert_eq!(future, ChangeKind::Unknown);
    }
}
