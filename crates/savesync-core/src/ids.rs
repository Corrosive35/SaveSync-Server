use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

macro_rules! uuid_id {
    ($(#[$meta:meta])* $name:ident, $generator:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub Uuid);

        impl $name {
            pub fn generate() -> Self {
                Self(Uuid::$generator())
            }

            pub const fn as_uuid(&self) -> &Uuid {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(&self.0.hyphenated(), f)
            }
        }

        impl FromStr for $name {
            type Err = uuid::Error;

            fn from_str(text: &str) -> Result<Self, Self::Err> {
                Uuid::try_parse(text).map(Self)
            }
        }
    };
}

uuid_id!(ServerId, new_v4);
uuid_id!(DeviceId, new_v4);
uuid_id!(SnapshotId, now_v7);
uuid_id!(
    /// UUID v4 : sert aussi de capacité secrète pour le suivi de la demande.
    PairingRequestId,
    new_v4
);
uuid_id!(UploadId, new_v4);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_parse_round_trip() {
        let id = DeviceId::generate();
        let text = id.to_string();
        assert_eq!(text, text.to_lowercase());
        assert_eq!(text.len(), 36);
        assert_eq!(text.parse::<DeviceId>().unwrap(), id);
        assert!("pas-un-uuid".parse::<DeviceId>().is_err());
    }

    #[test]
    fn snapshot_ids_are_v7_and_others_v4() {
        assert_eq!(SnapshotId::generate().as_uuid().get_version_num(), 7);
        assert_eq!(PairingRequestId::generate().as_uuid().get_version_num(), 4);
        assert_eq!(UploadId::generate().as_uuid().get_version_num(), 4);
    }

    #[test]
    fn serde_is_a_plain_string() {
        let id: ServerId = "6f1c3c4e-1f43-4a6b-9a54-1f0b8a2f6c11".parse().unwrap();
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, "\"6f1c3c4e-1f43-4a6b-9a54-1f0b8a2f6c11\"");
        assert_eq!(serde_json::from_str::<ServerId>(&json).unwrap(), id);
    }
}
