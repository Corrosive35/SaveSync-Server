use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Entier plutôt que RFC 3339 : forme canonique unique, car le manifeste est haché.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct UnixMillis(pub i64);

impl UnixMillis {
    pub const EPOCH: Self = Self(0);

    pub fn now() -> Self {
        Self::from_system_time(SystemTime::now())
    }

    pub fn from_system_time(time: SystemTime) -> Self {
        match time.duration_since(UNIX_EPOCH) {
            Ok(after) => Self(i64::try_from(after.as_millis()).unwrap_or(i64::MAX)),
            Err(before) => {
                let before = before.duration();
                let mut millis = i64::try_from(before.as_millis()).unwrap_or(i64::MAX);
                if before.subsec_nanos() % 1_000_000 != 0 {
                    millis = millis.saturating_add(1); // arrondi vers le passé, comme après l'epoch
                }
                Self(-millis)
            }
        }
    }

    pub fn to_system_time(self) -> Option<SystemTime> {
        let offset = Duration::from_millis(self.0.unsigned_abs());
        if self.0 >= 0 {
            UNIX_EPOCH.checked_add(offset)
        } else {
            UNIX_EPOCH.checked_sub(offset)
        }
    }

    pub const fn as_millis(self) -> i64 {
        self.0
    }
}

impl fmt::Display for UnixMillis {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_through_system_time() {
        let instant = UnixMillis(1_764_424_800_123);
        assert_eq!(UnixMillis::from_system_time(instant.to_system_time().unwrap()), instant);
        let before = UnixMillis(-86_400_000);
        assert_eq!(UnixMillis::from_system_time(before.to_system_time().unwrap()), before);
    }

    #[test]
    fn rounds_towards_the_past() {
        let after = UNIX_EPOCH + Duration::from_micros(1_500);
        assert_eq!(UnixMillis::from_system_time(after), UnixMillis(1));
        let before = UNIX_EPOCH - Duration::from_micros(1_500);
        assert_eq!(UnixMillis::from_system_time(before), UnixMillis(-2));
    }

    #[test]
    fn serializes_as_a_plain_integer() {
        assert_eq!(serde_json::to_string(&UnixMillis(42)).unwrap(), "42");
        assert_eq!(serde_json::from_str::<UnixMillis>("-7").unwrap(), UnixMillis(-7));
    }

    #[test]
    fn now_is_after_2025() {
        assert!(UnixMillis::now() > UnixMillis(1_735_689_600_000));
    }
}
