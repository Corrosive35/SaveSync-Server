use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Une adresse IPv6 compte pour son préfixe /64 : un poste en a des milliards à sa disposition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    V4(Ipv4Addr),
    V6Prefix(u64),
    /// Partagé par les adresses arrivées quand la table est pleine : jamais plus permissif qu'une adresse suivie.
    Overflow,
}

impl Key {
    fn of(ip: IpAddr) -> Self {
        match ip.to_canonical() {
            IpAddr::V4(v4) => Self::V4(v4),
            IpAddr::V6(v6) => Self::V6Prefix((u128::from(v6) >> 64) as u64),
        }
    }
}

#[derive(Debug, Default)]
struct Table {
    hits: HashMap<Key, (Instant, u32)>,
    purged_at: Option<Instant>,
}

#[derive(Debug)]
pub struct RateLimiter {
    max: u32,
    window: Duration,
    table: Mutex<Table>,
}

const MAX_TRACKED: usize = 10_000;
/// Une rafale d'adresses nouvelles ne fait pas parcourir toute la table à chaque requête.
const PURGE_EVERY: Duration = Duration::from_secs(1);

impl RateLimiter {
    pub fn new(max: u32, window: Duration) -> Self {
        Self {
            max,
            window,
            table: Mutex::new(Table::default()),
        }
    }

    pub fn check(&self, ip: IpAddr) -> bool {
        self.check_at(ip, Instant::now())
    }

    fn check_at(&self, ip: IpAddr, now: Instant) -> bool {
        let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        let mut key = Key::of(ip);
        if !table.hits.contains_key(&key) && table.hits.len() >= MAX_TRACKED {
            if table.purged_at.is_none_or(|at| now.duration_since(at) >= PURGE_EVERY) {
                let window = self.window;
                table.hits.retain(|_, (start, _)| now.duration_since(*start) < window);
                table.purged_at = Some(now);
            }
            if table.hits.len() >= MAX_TRACKED {
                key = Key::Overflow;
            }
        }
        let entry = table.hits.entry(key).or_insert((now, 0));
        if now.duration_since(entry.0) >= self.window {
            *entry = (now, 0);
        }
        if entry.1 >= self.max {
            return false;
        }
        entry.1 += 1;
        true
    }

    #[cfg(test)]
    fn tracked(&self) -> usize {
        self.table.lock().unwrap_or_else(PoisonError::into_inner).hits.len()
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv6Addr;

    use super::*;

    #[test]
    fn limits_per_address_and_window() {
        let limiter = RateLimiter::new(2, Duration::from_secs(60));
        let a: IpAddr = "10.0.0.1".parse().unwrap();
        let b: IpAddr = "10.0.0.2".parse().unwrap();
        let t0 = Instant::now();
        assert!(limiter.check_at(a, t0));
        assert!(limiter.check_at(a, t0));
        assert!(!limiter.check_at(a, t0));
        assert!(limiter.check_at(b, t0));
        assert!(limiter.check_at(a, t0 + Duration::from_secs(61)));
    }

    #[test]
    fn ipv6_counts_per_prefix_and_mapped_ipv4_as_ipv4() {
        let limiter = RateLimiter::new(2, Duration::from_secs(60));
        let t0 = Instant::now();
        assert!(limiter.check_at("2001:db8:1:2::1".parse().unwrap(), t0));
        assert!(limiter.check_at("2001:db8:1:2::ffff".parse().unwrap(), t0));
        assert!(!limiter.check_at("2001:db8:1:2:abcd::9".parse().unwrap(), t0));
        assert!(limiter.check_at("2001:db8:1:3::1".parse().unwrap(), t0));
        assert!(limiter.check_at("10.0.0.7".parse().unwrap(), t0));
        assert!(limiter.check_at("::ffff:10.0.0.7".parse().unwrap(), t0));
        assert!(!limiter.check_at("10.0.0.7".parse().unwrap(), t0));
    }

    #[test]
    fn memory_stays_bounded_without_loosening_the_limit() {
        let limiter = RateLimiter::new(3, Duration::from_secs(600));
        let t0 = Instant::now();
        let prefix = |i: u64| IpAddr::V6(Ipv6Addr::from(u128::from(i + 1) << 64));
        for i in 0..MAX_TRACKED as u64 {
            assert!(limiter.check_at(prefix(i), t0));
        }
        assert_eq!(limiter.tracked(), MAX_TRACKED);
        let mut allowed = 0;
        for i in 0..5_000 {
            if limiter.check_at(prefix(MAX_TRACKED as u64 + i), t0) {
                allowed += 1;
            }
        }
        assert_eq!(allowed, 3, "les adresses en trop partagent une seule limite");
        assert_eq!(limiter.tracked(), MAX_TRACKED + 1);
        for _ in 0..2 {
            assert!(
                limiter.check_at(prefix(0), t0),
                "une adresse déjà suivie garde sa propre limite"
            );
        }
        assert!(!limiter.check_at(prefix(0), t0));

        let later = t0 + Duration::from_secs(601);
        assert!(limiter.check_at(prefix(MAX_TRACKED as u64 + 9_999), later));
        assert_eq!(
            limiter.tracked(),
            1,
            "les entrées expirées partent quand la table est pleine"
        );
    }
}
