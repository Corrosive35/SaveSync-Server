use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use reqwest::{Client, Url};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::db::{self, meta_keys};
use crate::state::AppState;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const REPEAT_AFTER: Duration = Duration::from_secs(24 * 3600);
const MAX_URL_LEN: usize = 2048;
const MAX_TOKEN_LEN: usize = 512;
pub const DEFAULT_SILENT_DAYS: u32 = 30;
pub const MAX_SILENT_DAYS: u32 = 365;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Service {
    Ntfy,
    Discord,
    Gotify,
}

impl Service {
    pub const ALL: [Self; 3] = [Self::Ntfy, Self::Discord, Self::Gotify];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Ntfy => "ntfy",
            Self::Discord => "Discord",
            Self::Gotify => "Gotify",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Conflict,
    DiskLow,
    DeviceSilent,
    IntegrityError,
}

/// Secrets : l'adresse (sujet ntfy, webhook Discord) et le jeton. Jamais renvoyés par l'API, jamais journalisés.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub enabled: bool,
    pub url: String,
    #[serde(default)]
    pub token: Option<String>,
}

fn yes() -> bool {
    true
}

fn default_silent_days() -> u32 {
    DEFAULT_SILENT_DAYS
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub ntfy: Option<Target>,
    #[serde(default)]
    pub discord: Option<Target>,
    #[serde(default)]
    pub gotify: Option<Target>,
    #[serde(default = "yes")]
    pub on_conflict: bool,
    #[serde(default = "yes")]
    pub on_disk_low: bool,
    #[serde(default = "yes")]
    pub on_device_silent: bool,
    #[serde(default = "yes")]
    pub on_integrity_error: bool,
    /// 0 : pas d'alerte « appareil muet ».
    #[serde(default = "default_silent_days")]
    pub device_silent_days: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            ntfy: None,
            discord: None,
            gotify: None,
            on_conflict: true,
            on_disk_low: true,
            on_device_silent: true,
            on_integrity_error: true,
            device_silent_days: DEFAULT_SILENT_DAYS,
        }
    }
}

impl Settings {
    pub fn target(&self, service: Service) -> Option<&Target> {
        match service {
            Service::Ntfy => self.ntfy.as_ref(),
            Service::Discord => self.discord.as_ref(),
            Service::Gotify => self.gotify.as_ref(),
        }
    }

    fn target_mut(&mut self, service: Service) -> &mut Option<Target> {
        match service {
            Service::Ntfy => &mut self.ntfy,
            Service::Discord => &mut self.discord,
            Service::Gotify => &mut self.gotify,
        }
    }

    pub fn wants(&self, event: Event) -> bool {
        match event {
            Event::Conflict => self.on_conflict,
            Event::DiskLow => self.on_disk_low,
            Event::DeviceSilent => self.on_device_silent && self.device_silent_days > 0,
            Event::IntegrityError => self.on_integrity_error,
        }
    }
}

pub fn load(conn: &Connection) -> rusqlite::Result<Settings> {
    Ok(db::get_meta(conn, meta_keys::NOTIFICATIONS)?
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default())
}

pub fn save(conn: &Connection, settings: &Settings) -> rusqlite::Result<()> {
    let text = serde_json::to_string(settings).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    db::set_meta(conn, meta_keys::NOTIFICATIONS, &text)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetView {
    pub configured: bool,
    pub enabled: bool,
    /// Adresse masquée : protocole et hôte seulement.
    pub address: Option<String>,
    pub token_set: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsView {
    pub ntfy: TargetView,
    pub discord: TargetView,
    pub gotify: TargetView,
    pub on_conflict: bool,
    pub on_disk_low: bool,
    pub on_device_silent: bool,
    pub on_integrity_error: bool,
    pub device_silent_days: u32,
}

fn mask(url: &str) -> String {
    match Url::parse(url) {
        Ok(url) => {
            let host = url.host_str().unwrap_or("?");
            let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
            let hidden = url.path().trim_matches('/').is_empty() && url.query().is_none();
            format!("{}://{host}{port}/{}", url.scheme(), if hidden { "" } else { "…" })
        }
        Err(_) => "…".into(),
    }
}

impl From<&Settings> for SettingsView {
    fn from(settings: &Settings) -> Self {
        let view = |target: Option<&Target>| TargetView {
            configured: target.is_some(),
            enabled: target.is_some_and(|t| t.enabled),
            address: target.map(|t| mask(&t.url)),
            token_set: target.is_some_and(|t| t.token.is_some()),
        };
        Self {
            ntfy: view(settings.ntfy.as_ref()),
            discord: view(settings.discord.as_ref()),
            gotify: view(settings.gotify.as_ref()),
            on_conflict: settings.on_conflict,
            on_disk_low: settings.on_disk_low,
            on_device_silent: settings.on_device_silent,
            on_integrity_error: settings.on_integrity_error,
            device_silent_days: settings.device_silent_days,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetUpdate {
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Absente ou vide : inchangée.
    #[serde(default)]
    pub url: Option<String>,
    /// Absent : inchangé ; vide : retiré.
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub remove: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsUpdate {
    #[serde(default)]
    pub ntfy: Option<TargetUpdate>,
    #[serde(default)]
    pub discord: Option<TargetUpdate>,
    #[serde(default)]
    pub gotify: Option<TargetUpdate>,
    #[serde(default)]
    pub on_conflict: Option<bool>,
    #[serde(default)]
    pub on_disk_low: Option<bool>,
    #[serde(default)]
    pub on_device_silent: Option<bool>,
    #[serde(default)]
    pub on_integrity_error: Option<bool>,
    #[serde(default)]
    pub device_silent_days: Option<u32>,
}

impl SettingsUpdate {
    fn target(&self, service: Service) -> Option<&TargetUpdate> {
        match service {
            Service::Ntfy => self.ntfy.as_ref(),
            Service::Discord => self.discord.as_ref(),
            Service::Gotify => self.gotify.as_ref(),
        }
    }
}

pub fn validate_url(service: Service, text: &str) -> Result<String, String> {
    let text = text.trim();
    if text.len() > MAX_URL_LEN || text.chars().any(char::is_control) {
        return Err(format!("{} : adresse trop longue ou invalide", service.label()));
    }
    let url = Url::parse(text).map_err(|_| format!("{} : adresse invalide", service.label()))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(format!("{} : adresse http:// ou https:// attendue", service.label()));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!(
            "{} : pas d'identifiants dans l'adresse, utilisez le champ « jeton »",
            service.label()
        ));
    }
    if service == Service::Ntfy && ntfy_topic(&url).is_none() {
        return Err("ntfy : le sujet manque dans l'adresse (ex. https://ntfy.sh/mon-sujet)".into());
    }
    Ok(text.to_owned())
}

/// Les changements vont au journal d'audit : jamais de secret dedans.
pub fn apply_update(mut settings: Settings, update: &SettingsUpdate) -> Result<(Settings, Vec<String>), String> {
    let mut changes = Vec::new();
    for service in Service::ALL {
        let Some(change) = update.target(service) else {
            continue;
        };
        let label = service.label();
        let slot = settings.target_mut(service);
        if change.remove {
            if slot.take().is_some() {
                changes.push(format!("{label} retiré"));
            }
            continue;
        }
        let url = match change.url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
            Some(url) => Some(validate_url(service, url)?),
            None => None,
        };
        let mut target = match (slot.take(), url) {
            (Some(mut target), Some(url)) => {
                if target.url != url {
                    changes.push(format!("{label} : adresse modifiée"));
                }
                target.url = url;
                target
            }
            (Some(target), None) => target,
            (None, Some(url)) => {
                changes.push(format!("{label} ajouté"));
                Target {
                    enabled: true,
                    url,
                    token: None,
                }
            }
            (None, None) => {
                if change.enabled == Some(true) || change.token.is_some() {
                    return Err(format!("{label} : adresse manquante"));
                }
                continue;
            }
        };
        if let Some(token) = &change.token {
            let token = token.trim();
            if token.len() > MAX_TOKEN_LEN || token.chars().any(char::is_control) {
                return Err(format!("{label} : jeton invalide"));
            }
            let token = (!token.is_empty()).then(|| token.to_owned());
            if token != target.token {
                changes.push(format!(
                    "{label} : jeton {}",
                    if token.is_some() { "modifié" } else { "retiré" }
                ));
                target.token = token;
            }
        }
        if let Some(enabled) = change.enabled
            && enabled != target.enabled
        {
            target.enabled = enabled;
            changes.push(format!("{label} {}", if enabled { "activé" } else { "désactivé" }));
        }
        *slot = Some(target);
    }
    let flags = [
        (
            update.on_conflict,
            &mut settings.on_conflict,
            "deux parties différentes",
        ),
        (update.on_disk_low, &mut settings.on_disk_low, "disque presque plein"),
        (update.on_device_silent, &mut settings.on_device_silent, "appareil muet"),
        (
            update.on_integrity_error,
            &mut settings.on_integrity_error,
            "erreur d'intégrité",
        ),
    ];
    for (wanted, current, label) in flags {
        if let Some(wanted) = wanted
            && wanted != *current
        {
            *current = wanted;
            changes.push(format!(
                "alerte « {label} » {}",
                if wanted { "activée" } else { "désactivée" }
            ));
        }
    }
    if let Some(days) = update.device_silent_days {
        if days > MAX_SILENT_DAYS {
            return Err(format!("appareil muet : entre 0 et {MAX_SILENT_DAYS} jours"));
        }
        if days != settings.device_silent_days {
            settings.device_silent_days = days;
            changes.push(format!("appareil muet après {days} jour(s)"));
        }
    }
    Ok((settings, changes))
}

fn ntfy_topic(url: &Url) -> Option<(Url, String)> {
    let path = url.path().trim_end_matches('/');
    let (prefix, topic) = path.rsplit_once('/')?;
    if topic.is_empty() || url.query().is_some() {
        return None;
    }
    let mut base = url.clone();
    base.set_path(&format!("{prefix}/"));
    Some((base, topic.to_owned()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub title: String,
    pub body: String,
    pub urgent: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delivery {
    pub service: Service,
    pub ok: bool,
    pub error: Option<String>,
}

#[derive(Debug, Default)]
pub struct Notifier {
    client: OnceLock<Result<Client, String>>,
    recent: Mutex<HashMap<String, Instant>>,
}

fn build_client() -> Result<Client, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut roots = rustls::RootCertStore::empty();
    roots.add_parsable_certificates(webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter().cloned());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Client::builder()
        .tls_backend_preconfigured(config)
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("SaveSync-Server/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.without_url().to_string())
}

/// Jamais l'adresse dans le message : elle peut contenir un secret.
fn describe(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        "délai dépassé".into()
    } else if error.is_connect() {
        "connexion impossible".into()
    } else if let Some(status) = error.status() {
        format!("réponse HTTP {}", status.as_u16())
    } else {
        "envoi impossible".into()
    }
}

impl Notifier {
    fn client(&self) -> Result<&Client, String> {
        self.client.get_or_init(build_client).as_ref().map_err(Clone::clone)
    }

    /// En mémoire : un même sujet (jeu, appareil, disque) ne renotifie pas avant 24 h.
    fn first_in_a_while(&self, key: &str) -> bool {
        let mut recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        recent.retain(|_, at| now.duration_since(*at) < REPEAT_AFTER);
        if recent.contains_key(key) {
            return false;
        }
        recent.insert(key.to_owned(), now);
        true
    }

    pub async fn deliver(&self, service: Service, target: &Target, message: &Message) -> Result<(), String> {
        let client = self.client()?;
        let request = match service {
            Service::Ntfy => {
                let url = Url::parse(&target.url).map_err(|_| "adresse invalide".to_owned())?;
                let (base, topic) = ntfy_topic(&url).ok_or_else(|| "sujet manquant".to_owned())?;
                let mut request = client.post(base).json(&json!({
                    "topic": topic,
                    "title": message.title,
                    "message": message.body,
                    "priority": if message.urgent { 4 } else { 3 },
                    "tags": ["floppy_disk"],
                }));
                if let Some(token) = &target.token {
                    request = request.bearer_auth(token);
                }
                request
            }
            Service::Discord => client.post(&target.url).json(&json!({
                "username": "SaveSync",
                "embeds": [{
                    "title": message.title,
                    "description": message.body,
                    "color": if message.urgent { 0xC0392B } else { 0x2F6FDE },
                }],
            })),
            Service::Gotify => {
                let url = format!("{}/message", target.url.trim_end_matches('/'));
                let mut request = client.post(url).json(&json!({
                    "title": message.title,
                    "message": message.body,
                    "priority": if message.urgent { 8 } else { 5 },
                }));
                if let Some(token) = &target.token {
                    request = request.header("X-Gotify-Key", token);
                }
                request
            }
        };
        let response = request.send().await.map_err(|e| describe(&e))?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(format!("réponse HTTP {}", response.status().as_u16()))
        }
    }

    pub async fn deliver_all(&self, settings: &Settings, message: &Message, only_enabled: bool) -> Vec<Delivery> {
        let mut deliveries = Vec::new();
        for service in Service::ALL {
            let Some(target) = settings.target(service) else {
                continue;
            };
            if only_enabled && !target.enabled {
                continue;
            }
            let result = self.deliver(service, target, message).await;
            if let Err(error) = &result {
                tracing::warn!("notification {} non envoyée : {error}", service.label());
            }
            deliveries.push(Delivery {
                service,
                ok: result.is_ok(),
                error: result.err(),
            });
        }
        deliveries
    }
}

/// Ne bloque jamais l'appelant ; rien n'est écrit sur le disque.
pub fn send(state: &AppState, event: Event, subject: &str, message: Message) {
    let key = format!("{event:?}:{subject}");
    let state = state.clone();
    tokio::spawn(async move {
        let settings = match state.db.call(|conn| Ok(load(conn)?)).await {
            Ok(settings) => settings,
            Err(_) => return,
        };
        let any_enabled = Service::ALL
            .iter()
            .any(|s| settings.target(*s).is_some_and(|t| t.enabled));
        if !any_enabled || !settings.wants(event) || !state.notifier.first_in_a_while(&key) {
            return;
        }
        state.notifier.deliver_all(&settings, &message, true).await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(url: &str) -> TargetUpdate {
        TargetUpdate {
            url: Some(url.into()),
            ..Default::default()
        }
    }

    #[test]
    fn urls_are_checked() {
        assert!(validate_url(Service::Ntfy, "https://ntfy.sh/mon-sujet").is_ok());
        assert!(
            validate_url(Service::Ntfy, "https://ntfy.sh/").is_err(),
            "sujet manquant"
        );
        assert!(validate_url(Service::Gotify, "http://192.168.1.20:8080").is_ok());
        assert!(validate_url(Service::Discord, "ftp://x/y").is_err());
        assert!(validate_url(Service::Discord, "https://moi:secret@x/y").is_err());
        assert!(validate_url(Service::Discord, "pas une adresse").is_err());
        let (base, topic) = ntfy_topic(&Url::parse("https://exemple.fr/ntfy/sauvegardes").unwrap()).unwrap();
        assert_eq!(
            (base.as_str(), topic.as_str()),
            ("https://exemple.fr/ntfy/", "sauvegardes")
        );
    }

    #[test]
    fn secrets_never_leave_through_the_view_or_the_changes() {
        let update = SettingsUpdate {
            discord: Some(target("https://discord.com/api/webhooks/123/SECRET")),
            ntfy: Some(TargetUpdate {
                token: Some("tk_SECRET".into()),
                ..target("https://ntfy.sh/SECRET-topic")
            }),
            device_silent_days: Some(7),
            ..Default::default()
        };
        let (settings, changes) = apply_update(Settings::default(), &update).unwrap();
        let view = serde_json::to_string(&SettingsView::from(&settings)).unwrap();
        assert!(!view.contains("SECRET"), "{view}");
        assert!(!changes.join(" ").contains("SECRET"), "{changes:?}");
        let view = SettingsView::from(&settings);
        assert_eq!(view.discord.address.as_deref(), Some("https://discord.com/…"));
        assert!(view.ntfy.token_set && view.ntfy.enabled);
        assert!(!view.gotify.configured);

        let keep = SettingsUpdate {
            ntfy: Some(TargetUpdate {
                enabled: Some(false),
                url: Some(String::new()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let (kept, _) = apply_update(settings.clone(), &keep).unwrap();
        let ntfy = kept.ntfy.unwrap();
        assert_eq!(ntfy.url, "https://ntfy.sh/SECRET-topic", "adresse vide = inchangée");
        assert_eq!(ntfy.token.as_deref(), Some("tk_SECRET"));
        assert!(!ntfy.enabled);

        let clear = SettingsUpdate {
            ntfy: Some(TargetUpdate {
                token: Some(" ".into()),
                ..Default::default()
            }),
            discord: Some(TargetUpdate {
                remove: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        let (cleared, _) = apply_update(settings, &clear).unwrap();
        assert_eq!(cleared.ntfy.unwrap().token, None);
        assert_eq!(cleared.discord, None);
    }

    #[test]
    fn refuses_incomplete_targets() {
        let enable_nothing = SettingsUpdate {
            gotify: Some(TargetUpdate {
                enabled: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(apply_update(Settings::default(), &enable_nothing).is_err());
        let too_long = SettingsUpdate {
            device_silent_days: Some(MAX_SILENT_DAYS + 1),
            ..Default::default()
        };
        assert!(apply_update(Settings::default(), &too_long).is_err());
    }

    #[test]
    fn the_https_client_builds_with_embedded_roots() {
        assert!(build_client().is_ok());
        assert!(!webpki_root_certs::TLS_SERVER_ROOT_CERTS.is_empty());
    }

    #[test]
    fn repeats_are_held_back() {
        let notifier = Notifier::default();
        assert!(notifier.first_in_a_while("Conflict:steam:620"));
        assert!(!notifier.first_in_a_while("Conflict:steam:620"));
        assert!(notifier.first_in_a_while("Conflict:steam:70"));
    }
}
