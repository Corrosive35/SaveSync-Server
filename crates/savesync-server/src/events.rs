use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use savesync_core::api::ServerEvent;
use tokio::sync::{broadcast, watch};

const CAPACITY: usize = 256;

/// Tout reste en mémoire : un client connecté n'écrit rien sur le disque.
#[derive(Debug)]
pub struct EventHub {
    sender: broadcast::Sender<ServerEvent>,
    closed: watch::Sender<bool>,
    access: watch::Sender<u64>,
    clients: Arc<AtomicU64>,
}

impl Default for EventHub {
    fn default() -> Self {
        Self::new()
    }
}

impl EventHub {
    pub fn new() -> Self {
        let (sender, _) = broadcast::channel(CAPACITY);
        let (closed, _) = watch::channel(false);
        let (access, _) = watch::channel(0);
        Self {
            sender,
            closed,
            access,
            clients: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn publish(&self, event: ServerEvent) {
        let _ = self.sender.send(event);
    }

    pub fn subscribe(&self) -> (broadcast::Receiver<ServerEvent>, watch::Receiver<bool>) {
        (self.sender.subscribe(), self.closed.subscribe())
    }

    /// Termine les flux ouverts : sans cela, l'arrêt du serveur attendrait leurs clients.
    pub fn close(&self) {
        self.closed.send_replace(true);
    }

    /// Un flux n'est authentifié qu'à l'ouverture : après un retrait d'appareil ou une déconnexion, chacun revérifie.
    pub fn access_revoked(&self) {
        self.access.send_modify(|generation| *generation += 1);
    }

    pub fn access_changes(&self) -> watch::Receiver<u64> {
        self.access.subscribe()
    }

    pub fn try_connect(&self, max: u64) -> Option<ClientGuard> {
        self.clients
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| (n < max).then_some(n + 1))
            .ok()
            .map(|_| ClientGuard(Arc::clone(&self.clients)))
    }

    pub fn clients(&self) -> u64 {
        self.clients.load(Ordering::Relaxed)
    }
}

pub struct ClientGuard(Arc<AtomicU64>);

impl Drop for ClientGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_limit_is_atomic() {
        let hub = EventHub::new();
        let first = hub.try_connect(2).unwrap();
        let second = hub.try_connect(2).unwrap();
        assert!(hub.try_connect(2).is_none());
        drop(first);
        assert_eq!(hub.clients(), 1);
        assert!(hub.try_connect(2).is_some());
        drop(second);
        assert_eq!(hub.clients(), 0);
    }
}
