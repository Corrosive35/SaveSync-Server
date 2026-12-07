use std::env;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use savesync_core::api::{DEFAULT_KEEP_LAST, DEFAULT_PORT};
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdvertiseUrl {
    /// Adresse IP annoncée (`None` : adresses détectées automatiquement, seul le port change).
    pub ip: Option<IpAddr>,
    pub port: u16,
}

impl AdvertiseUrl {
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let invalid = || ConfigError::Invalid("SAVESYNC_ADVERTISE_URL", text.to_owned());
        let rest = text.trim();
        let rest = rest.strip_prefix("https://").unwrap_or(rest);
        if rest.starts_with("http://") {
            return Err(invalid());
        }
        let rest = rest.trim_end_matches('/');
        if rest.is_empty() || rest.contains('/') {
            return Err(invalid());
        }
        let (host, port) = if let Some(inner) = rest.strip_prefix('[') {
            let (host, after) = inner.split_once(']').ok_or_else(invalid)?;
            let port = match after.strip_prefix(':') {
                Some(port) => Some(port),
                None if after.is_empty() => None,
                None => return Err(invalid()),
            };
            (host, port)
        } else if rest.matches(':').count() > 1 {
            (rest, None) // IPv6 sans crochets ni port
        } else {
            match rest.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (rest, None),
            }
        };
        let port = match port {
            Some(port) => port.parse().map_err(|_| invalid())?,
            None => DEFAULT_PORT,
        };
        if host.is_empty() {
            return Err(invalid());
        }
        Ok(Self {
            ip: host.parse().ok(),
            port,
        })
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub data_dir: PathBuf,
    /// Sur Unraid : sur le cache, jamais sous `/mnt/user` (FUSE).
    pub db_path: PathBuf,
    pub bind: SocketAddr,
    pub server_name: String,
    pub mdns: bool,
    pub advertise: Option<AdvertiseUrl>,
    pub allow_unmounted: bool,
    pub min_free_bytes: u64,
    pub max_blob_bytes: u64,
    pub gc_interval: Duration,
    pub gc_grace: Duration,
    pub admin_key: Option<String>,
    pub tls_cert: Option<PathBuf>,
    pub tls_key: Option<PathBuf>,
    pub default_keep_last: u32,
    pub zstd_level: i32,
    pub db_backups_kept: usize,
    /// `/metrics` n'existe que si ce jeton est défini.
    pub metrics_token: Option<String>,
    /// Faux seulement pour imiter un serveur sans envoi par morceaux dans les essais.
    pub resumable_uploads: bool,
    /// HTTP/1.1 : une connexion qui n'envoie pas ses en-têtes à temps est fermée (clients lents).
    pub header_read_timeout: Duration,
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("variable {0} : valeur invalide « {1} »")]
    Invalid(&'static str, String),
}

impl Config {
    pub fn with_data_dir(data_dir: impl Into<PathBuf>) -> Self {
        let data_dir = data_dir.into();
        Self {
            db_path: data_dir.join("savesync.sqlite"),
            data_dir,
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), DEFAULT_PORT),
            server_name: default_server_name(),
            mdns: true,
            advertise: None,
            allow_unmounted: false,
            min_free_bytes: 1024 * MIB,
            max_blob_bytes: 16 * 1024 * MIB,
            gc_interval: Duration::from_secs(24 * 3600),
            gc_grace: Duration::from_secs(24 * 3600),
            admin_key: None,
            tls_cert: None,
            tls_key: None,
            default_keep_last: DEFAULT_KEEP_LAST,
            zstd_level: 3,
            db_backups_kept: 7,
            metrics_token: None,
            resumable_uploads: true,
            header_read_timeout: Duration::from_secs(30),
        }
    }

    pub fn for_tests(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            server_name: "Test".into(),
            mdns: false,
            allow_unmounted: true,
            min_free_bytes: 0,
            gc_interval: Duration::from_secs(24 * 3600),
            gc_grace: Duration::ZERO,
            admin_key: Some("test-admin-key-0123456789".into()),
            ..Self::with_data_dir(data_dir)
        }
    }

    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|name| env::var(name).ok().filter(|value| !value.trim().is_empty()))
    }

    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let data_dir = PathBuf::from(get("SAVESYNC_DATA_DIR").unwrap_or_else(|| "/data".into()));
        let mut config = Self::with_data_dir(&data_dir);
        if let Some(path) = get("SAVESYNC_DB_PATH") {
            config.db_path = PathBuf::from(path);
        }
        let port = parse_or(&get, "SAVESYNC_PORT", DEFAULT_PORT)?;
        let ip = match get("SAVESYNC_BIND") {
            Some(text) => text
                .trim()
                .parse()
                .map_err(|_| ConfigError::Invalid("SAVESYNC_BIND", text))?,
            None => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        };
        config.bind = SocketAddr::new(ip, port);
        if let Some(name) = get("SAVESYNC_SERVER_NAME") {
            config.server_name = name.trim().chars().take(63).collect();
        }
        config.mdns = parse_bool(&get, "SAVESYNC_MDNS", true)?;
        config.advertise = get("SAVESYNC_ADVERTISE_URL")
            .map(|text| AdvertiseUrl::parse(&text))
            .transpose()?;
        config.allow_unmounted = parse_bool(&get, "SAVESYNC_ALLOW_UNMOUNTED", false)?;
        config.min_free_bytes = parse_or(&get, "SAVESYNC_MIN_FREE_MB", 1024u64)?.saturating_mul(MIB);
        config.max_blob_bytes = parse_or(&get, "SAVESYNC_MAX_FILE_MB", 16 * 1024u64)?.saturating_mul(MIB);
        config.gc_interval = hours(parse_or(&get, "SAVESYNC_GC_INTERVAL_HOURS", 24u64)?.max(1));
        config.gc_grace = hours(parse_or(&get, "SAVESYNC_GC_GRACE_HOURS", 24u64)?);
        config.admin_key = get("SAVESYNC_ADMIN_KEY");
        if let Some(key) = &config.admin_key
            && key.trim().chars().count() < 12
        {
            return Err(ConfigError::Invalid(
                "SAVESYNC_ADMIN_KEY",
                "(12 caractères au moins)".into(),
            ));
        }
        config.tls_cert = get("SAVESYNC_TLS_CERT").map(PathBuf::from);
        config.tls_key = get("SAVESYNC_TLS_KEY").map(PathBuf::from);
        if config.tls_cert.is_some() != config.tls_key.is_some() {
            return Err(ConfigError::Invalid(
                "SAVESYNC_TLS_CERT",
                "(SAVESYNC_TLS_CERT et SAVESYNC_TLS_KEY vont ensemble)".into(),
            ));
        }
        config.default_keep_last = parse_or(&get, "SAVESYNC_KEEP_LAST", DEFAULT_KEEP_LAST)?.max(1);
        config.metrics_token = get("SAVESYNC_METRICS_TOKEN").map(|token| token.trim().to_owned());
        if let Some(token) = &config.metrics_token
            && token.chars().count() < 16
        {
            return Err(ConfigError::Invalid(
                "SAVESYNC_METRICS_TOKEN",
                "(16 caractères au moins)".into(),
            ));
        }
        Ok(config)
    }

    pub fn blobs_dir(&self) -> PathBuf {
        self.data_dir.join("blobs")
    }

    /// Même système de fichiers que les blobs : le renommage est atomique.
    pub fn tmp_dir(&self) -> PathBuf {
        self.data_dir.join("tmp")
    }

    pub fn tls_dir(&self) -> PathBuf {
        self.data_dir.join("tls")
    }

    pub fn backups_dir(&self) -> PathBuf {
        self.data_dir.join("backups")
    }

    pub fn quarantine_dir(&self) -> PathBuf {
        self.data_dir.join("quarantine")
    }

    pub fn db_outside_data(&self) -> bool {
        let db_dir = self.db_path.parent().unwrap_or(Path::new("."));
        !db_dir.starts_with(&self.data_dir)
    }
}

const MIB: u64 = 1024 * 1024;

fn hours(count: u64) -> Duration {
    Duration::from_secs(count.saturating_mul(3600))
}

fn parse_or<T: std::str::FromStr>(
    get: &impl Fn(&str) -> Option<String>,
    name: &'static str,
    default: T,
) -> Result<T, ConfigError> {
    match get(name) {
        Some(text) => text.trim().parse().map_err(|_| ConfigError::Invalid(name, text)),
        None => Ok(default),
    }
}

fn parse_bool(get: &impl Fn(&str) -> Option<String>, name: &'static str, default: bool) -> Result<bool, ConfigError> {
    match get(name) {
        Some(text) => match text.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "oui" | "on" => Ok(true),
            "0" | "false" | "no" | "non" | "off" => Ok(false),
            _ => Err(ConfigError::Invalid(name, text)),
        },
        None => Ok(default),
    }
}

fn default_server_name() -> String {
    let from_file = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .or_else(|_| std::fs::read_to_string("/etc/hostname"))
        .ok();
    let name = from_file
        .or_else(|| env::var("COMPUTERNAME").ok())
        .or_else(|| env::var("HOSTNAME").ok())
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty() && name != "localhost");
    match name {
        Some(name) => name.chars().take(63).collect(),
        None => "SaveSync".into(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn defaults() {
        let config = Config::from_lookup(lookup(&[])).unwrap();
        assert_eq!(config.data_dir, PathBuf::from("/data"));
        assert_eq!(config.db_path, PathBuf::from("/data/savesync.sqlite"));
        assert_eq!(config.bind.port(), DEFAULT_PORT);
        assert!(config.mdns);
        assert!(!config.allow_unmounted);
        assert!(!config.db_outside_data());
        assert_eq!(config.default_keep_last, DEFAULT_KEEP_LAST);
    }

    #[test]
    fn overrides() {
        let config = Config::from_lookup(lookup(&[
            ("SAVESYNC_DATA_DIR", "/srv/saves"),
            ("SAVESYNC_DB_PATH", "/db/savesync.sqlite"),
            ("SAVESYNC_PORT", "8443"),
            ("SAVESYNC_MDNS", "non"),
            ("SAVESYNC_ALLOW_UNMOUNTED", "1"),
            ("SAVESYNC_ADVERTISE_URL", "https://192.168.1.20:7421/"),
            ("SAVESYNC_GC_GRACE_HOURS", "0"),
        ]))
        .unwrap();
        assert_eq!(config.blobs_dir(), PathBuf::from("/srv/saves/blobs"));
        assert!(config.db_outside_data());
        assert_eq!(config.bind.port(), 8443);
        assert!(!config.mdns);
        assert!(config.allow_unmounted);
        assert_eq!(config.gc_grace, Duration::ZERO);
        assert_eq!(
            config.advertise,
            Some(AdvertiseUrl {
                ip: Some("192.168.1.20".parse().unwrap()),
                port: 7421
            })
        );
        assert!(Config::from_lookup(lookup(&[("SAVESYNC_PORT", "x")])).is_err());
        assert!(Config::from_lookup(lookup(&[("SAVESYNC_ADMIN_KEY", "court")])).is_err());
        assert!(Config::from_lookup(lookup(&[("SAVESYNC_TLS_CERT", "/c.pem")])).is_err());
        assert!(Config::from_lookup(lookup(&[("SAVESYNC_METRICS_TOKEN", "court")])).is_err());
        let metrics = Config::from_lookup(lookup(&[("SAVESYNC_METRICS_TOKEN", " jeton-de-supervision-123 ")])).unwrap();
        assert_eq!(metrics.metrics_token.as_deref(), Some("jeton-de-supervision-123"));
    }

    #[test]
    fn advertise_forms() {
        let parse = |text| AdvertiseUrl::parse(text).unwrap();
        assert_eq!(parse("10.0.0.2").port, DEFAULT_PORT);
        assert_eq!(parse("https://tower:9000").ip, None);
        assert_eq!(parse("https://tower:9000").port, 9000);
        assert_eq!(parse("[fe80::1]:7000").ip, Some("fe80::1".parse().unwrap()));
        assert_eq!(parse("fe80::1").ip, Some("fe80::1".parse().unwrap()));
        for bad in ["", "http://x", "https://x/chemin", "x:port"] {
            assert!(AdvertiseUrl::parse(bad).is_err(), "{bad}");
        }
    }
}
