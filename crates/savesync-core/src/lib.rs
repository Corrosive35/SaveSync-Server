#![forbid(unsafe_code)]

macro_rules! serde_via_str {
    ($ty:ty) => {
        impl serde::Serialize for $ty {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_str(self)
            }
        }

        impl<'de> serde::Deserialize<'de> for $ty {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let text = <String as serde::Deserialize>::deserialize(deserializer)?;
                text.parse().map_err(serde::de::Error::custom)
            }
        }
    };
}

pub mod api;
pub mod diff;
pub mod game_key;
pub mod hash;
pub mod ids;
pub mod invite;
pub mod logical_path;
pub mod pairing;
pub mod registry;
pub mod save_location;
pub mod snapshot;
pub mod time;

pub use game_key::{GameKey, GameKeyError, slugify};
pub use hash::{Sha256, Sha256Hasher};
pub use ids::{DeviceId, PairingRequestId, ServerId, SnapshotId, UploadId};
pub use logical_path::{LogicalPath, PathError, RootToken};
pub use save_location::{
    LocationSource, NewSaveLocation, PatternError, SaveLocation, SaveLocationKind, SavePattern, is_sensitive_path,
};
pub use snapshot::{Entry, ManifestError, SnapshotManifest, SnapshotReason};
pub use time::UnixMillis;
