use std::collections::HashMap;

use mdns_sd::{ServiceDaemon, ServiceInfo};
use savesync_core::api::{MDNS_SERVICE_TYPE, ServerInfo, mdns::TxtRecord};

use crate::config::AdvertiseUrl;
use crate::tls::sanitize_dns_label;

pub struct Announcer {
    daemon: ServiceDaemon,
    fullname: String,
}

/// En Docker, l'annonce ne traverse pas le réseau bridge : réseau `host` ou `br0`.
pub fn announce(info: &ServerInfo, port: u16, advertise: Option<&AdvertiseUrl>) -> Option<Announcer> {
    match try_announce(info, port, advertise) {
        Ok(announcer) => Some(announcer),
        Err(e) => {
            tracing::warn!("annonce mDNS impossible ({e}) : les appareils devront saisir l'adresse du serveur");
            None
        }
    }
}

fn try_announce(info: &ServerInfo, port: u16, advertise: Option<&AdvertiseUrl>) -> Result<Announcer, mdns_sd::Error> {
    let daemon = ServiceDaemon::new()?;
    let label = match sanitize_dns_label(&info.name) {
        label if label.is_empty() => "savesync".to_owned(),
        label => label,
    };
    let host_name = format!("{label}.local.");
    let instance: String = info.name.chars().take(63).collect();
    let txt: HashMap<String, String> = TxtRecord {
        server_id: info.server_id,
        server_version: info.server_version.clone(),
        api_version: info.api_version,
        fingerprint: info.tls_fingerprint,
    }
    .to_properties()
    .into_iter()
    .map(|(key, value)| (key.to_owned(), value))
    .collect();
    let port = advertise.map_or(port, |a| a.port);
    let service = match advertise.and_then(|a| a.ip) {
        Some(ip) => ServiceInfo::new(MDNS_SERVICE_TYPE, &instance, &host_name, ip, port, txt)?,
        None => ServiceInfo::new(MDNS_SERVICE_TYPE, &instance, &host_name, "", port, txt)?.enable_addr_auto(),
    };
    let fullname = service.get_fullname().to_owned();
    daemon.register(service)?;
    tracing::info!("annonce mDNS : {fullname} (port {port})");
    Ok(Announcer { daemon, fullname })
}

impl Announcer {
    pub fn stop(self) {
        if let Ok(receiver) = self.daemon.unregister(&self.fullname) {
            let _ = receiver.recv_timeout(std::time::Duration::from_secs(1));
        }
        let _ = self.daemon.shutdown();
    }
}
