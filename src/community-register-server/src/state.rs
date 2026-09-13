use std::{
    collections::{BTreeMap, HashMap},
    net::SocketAddr,
    time::Instant,
};

use community::{Info, ServerInfo};
use community_server_shared::{
    backend::{BackendId, BackendInfo, BackendMembership, BackendServerInfo},
    registration::{IDLE_TIMEOUT, Registration},
};
use network::network::connection::NetworkConnectionId;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Key {
    Community(SocketAddr),
    Backend(BackendId),
}

struct Peer {
    addr: SocketAddr,
    connected_at: Instant,
    key: Option<Key>,
}

pub struct RegistryState {
    password: String,
    membership: BackendMembership,
    peers: HashMap<NetworkConnectionId, Peer>,
    communities: HashMap<SocketAddr, (NetworkConnectionId, ServerInfo)>,
    backends: BTreeMap<BackendId, (NetworkConnectionId, BackendServerInfo)>,
}

impl RegistryState {
    pub fn new(password: String, membership: BackendMembership) -> Self {
        Self {
            password,
            membership,
            peers: HashMap::new(),
            communities: HashMap::new(),
            backends: BTreeMap::new(),
        }
    }

    pub fn info(&self) -> Info {
        Info {
            servers: self
                .communities
                .iter()
                .map(|(&addr, (_, info))| (addr, info.clone()))
                .collect(),
        }
    }

    pub fn backend_info(&self) -> BackendInfo {
        BackendInfo {
            membership: self.membership.clone(),
            servers: self
                .backends
                .iter()
                .map(|(&id, (_, info))| (id, info.clone()))
                .collect(),
        }
    }

    pub(crate) fn connected(&mut self, id: NetworkConnectionId, addr: SocketAddr, now: Instant) {
        self.peers.insert(
            id,
            Peer {
                addr,
                connected_at: now,
                key: None,
            },
        );
    }

    /// Returns the previous connection to retire when an instance reconnects.
    pub(crate) fn register(
        &mut self,
        id: NetworkConnectionId,
        registration: Registration,
        now: Instant,
    ) -> anyhow::Result<Option<NetworkConnectionId>> {
        let peer = self
            .peers
            .get_mut(&id)
            .ok_or_else(|| anyhow::anyhow!("unknown connection"))?;
        anyhow::ensure!(
            peer.key.is_some() || now.duration_since(peer.connected_at) < IDLE_TIMEOUT,
            "registration expired"
        );
        let mut addr = peer.addr;
        let key = match &registration {
            Registration::Community(q) => {
                anyhow::ensure!(
                    q.password == self.password && q.port != 0,
                    "invalid registration"
                );
                addr.set_port(q.port);
                Key::Community(addr)
            }
            Registration::Backend(q) => {
                anyhow::ensure!(
                    q.password == self.password
                        && q.port != 0
                        && q.membership == self.membership
                        && self.membership.ids.contains(&q.id),
                    "invalid backend registration"
                );
                addr.set_port(q.port);
                Key::Backend(q.id)
            }
        };
        anyhow::ensure!(
            peer.key.is_none_or(|old| old == key),
            "registration identity changed"
        );
        peer.key = Some(key);
        let old = match registration {
            Registration::Community(q) => self
                .communities
                .insert(addr, (id, q.info))
                .map(|(id, _)| id),
            Registration::Backend(q) => self
                .backends
                .insert(
                    q.id,
                    (
                        id,
                        BackendServerInfo {
                            addr,
                            cert_hash: q.cert_hash,
                        },
                    ),
                )
                .map(|(id, _)| id),
        }
        .filter(|old| *old != id);
        if let Some(old) = old {
            self.disconnected(old);
        }
        Ok(old)
    }

    pub(crate) fn disconnected(&mut self, id: NetworkConnectionId) {
        if let Some(peer) = self.peers.remove(&id) {
            match peer.key {
                Some(Key::Community(addr))
                    if self
                        .communities
                        .get(&addr)
                        .is_some_and(|(owner, _)| *owner == id) =>
                {
                    self.communities.remove(&addr);
                }
                Some(Key::Backend(backend))
                    if self
                        .backends
                        .get(&backend)
                        .is_some_and(|(owner, _)| *owner == id) =>
                {
                    self.backends.remove(&backend);
                }
                _ => {}
            }
        }
    }

    pub(crate) fn expire_unregistered(&mut self, now: Instant) -> Vec<NetworkConnectionId> {
        let expired: Vec<_> = self
            .peers
            .iter()
            .filter_map(|(&id, peer)| {
                (peer.key.is_none() && now.duration_since(peer.connected_at) >= IDLE_TIMEOUT)
                    .then_some(id)
            })
            .collect();
        for &id in &expired {
            self.disconnected(id);
        }
        expired
    }
}
