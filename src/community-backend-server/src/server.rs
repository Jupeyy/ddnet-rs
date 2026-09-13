use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use base::steady_clock::SteadyClock;
use community_server_shared::backend::{
    BackendId, BackendMembership, BackendServerInfo, BackendToCommunity, CommunityToBackend,
};
use network::network::{
    connection::NetworkConnectionId,
    errors::KickType,
    event::NetworkEvent,
    event_generator::NetworkEventToGameEventGenerator,
    plugins::NetworkPlugins,
    quinn_network::QuinnNetwork,
    types::{
        NetworkInOrderChannel, NetworkServerCertAndKey, NetworkServerCertMode,
        NetworkServerCertModeResult, NetworkServerInitOptions,
    },
    utils::create_certifified_keys,
};
use tokio::sync::mpsc::{self, Receiver, Sender};

use crate::state::State;

const MAX_MESSAGE_BYTES: usize = 64 * 1024;

enum Event {
    Connected(NetworkConnectionId),
    Disconnected(NetworkConnectionId),
    Message(NetworkConnectionId, CommunityToBackend),
    Invalid(NetworkConnectionId),
}

struct EventGenerator(Sender<Event>);

#[async_trait]
impl NetworkEventToGameEventGenerator for EventGenerator {
    async fn generate_from_binary(&self, _: Duration, id: &NetworkConnectionId, bytes: &[u8]) {
        let message = if bytes.len() <= MAX_MESSAGE_BYTES {
            bincode::serde::decode_from_slice::<CommunityToBackend, _>(
                bytes,
                bincode::config::standard().with_limit::<MAX_MESSAGE_BYTES>(),
            )
            .ok()
            .filter(|(_, consumed)| *consumed == bytes.len())
            .map(|(message, _)| message)
        } else {
            None
        };
        let event = message.map_or(Event::Invalid(*id), |message| Event::Message(*id, message));
        let _ = self.0.send(event).await;
    }

    async fn generate_from_network_event(
        &self,
        _: Duration,
        id: &NetworkConnectionId,
        event: &NetworkEvent,
    ) -> bool {
        let event = match event {
            NetworkEvent::Connected { .. } => Event::Connected(*id),
            NetworkEvent::Disconnected(_) => Event::Disconnected(*id),
            _ => return false,
        };
        let _ = self.0.send(event).await;
        false
    }
}

pub struct Server {
    network: QuinnNetwork,
    receiver: Receiver<Event>,
    state: State<NetworkConnectionId>,
    pending: HashMap<NetworkConnectionId, Instant>,
    id: BackendId,
    membership: BackendMembership,
    password: String,
}

impl Server {
    /// Construct outside an async runtime, like other synchronous QuinnNetwork users.
    pub fn new(
        addr: &str,
        id: BackendId,
        membership: BackendMembership,
        password: String,
    ) -> anyhow::Result<(Self, BackendServerInfo)> {
        anyhow::ensure!(!password.is_empty(), "backend password must not be empty");
        let state = State::new(id, membership.clone())?;
        let (sender, receiver) = mpsc::channel(4096);
        let (cert, private_key) = create_certifified_keys();
        let (network, cert, addr, _) = QuinnNetwork::init_server(
            addr,
            Arc::new(EventGenerator(sender)),
            NetworkServerCertMode::FromCertAndPrivateKey(Box::new(NetworkServerCertAndKey {
                cert,
                private_key,
            })),
            &SteadyClock::start(),
            NetworkServerInitOptions::new()
                .with_max_thread_count(4)
                .with_timeout(Duration::from_secs(30))
                .with_keep_alive(Duration::from_secs(5)),
            NetworkPlugins::default(),
        )?;
        let cert_hash = match cert {
            NetworkServerCertModeResult::PubKeyHash { hash } => hash,
            NetworkServerCertModeResult::Cert { cert } => cert
                .tbs_certificate
                .subject_public_key_info
                .fingerprint_bytes()?,
        };
        Ok((
            Self {
                network,
                receiver,
                state,
                pending: HashMap::new(),
                id,
                membership,
                password,
            },
            BackendServerInfo { addr, cert_hash },
        ))
    }

    fn disconnect(&mut self, peer: NetworkConnectionId) {
        self.pending.remove(&peer);
        self.state.disconnect(peer, |id, message| {
            self.network
                .send_in_order_to(&message, &id, NetworkInOrderChannel::Global)
        });
    }

    fn reject(&mut self, peer: NetworkConnectionId) {
        self.disconnect(peer);
        self.network.kick(
            &peer,
            KickType::Kick("invalid backend protocol or authentication".into()),
        );
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::Connected(id) => {
                self.pending.insert(id, Instant::now());
            }
            Event::Disconnected(id) => self.disconnect(id),
            Event::Invalid(id) => self.reject(id),
            Event::Message(id, message) => {
                if let CommunityToBackend::Authenticate {
                    password,
                    membership,
                } = message
                {
                    if self.pending.remove(&id).is_some()
                        && password == self.password
                        && membership == self.membership
                    {
                        self.state.connect(id);
                        self.network.send_in_order_to(
                            &BackendToCommunity::Ready { id: self.id },
                            &id,
                            NetworkInOrderChannel::Global,
                        );
                    } else {
                        self.reject(id);
                    }
                    return;
                }
                if !self.state.contains(id) {
                    self.reject(id);
                    return;
                }
                let send = |id, message| {
                    self.network
                        .send_in_order_to(&message, &id, NetworkInOrderChannel::Global)
                };
                match message {
                    CommunityToBackend::SetOnline { account_id, online } => {
                        self.state.set_online(id, account_id, online, send)
                    }
                    CommunityToBackend::Subscribe { account_id } => {
                        self.state.subscribe(id, account_id, send)
                    }
                    CommunityToBackend::Unsubscribe { account_id } => {
                        self.state.unsubscribe(id, account_id)
                    }
                    CommunityToBackend::Authenticate { .. } => unreachable!(),
                }
            }
        }
    }

    pub async fn run(&mut self) {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        loop {
            tokio::select! {
                event = self.receiver.recv() => match event {
                    Some(event) => self.handle(event),
                    None => break,
                },
                _ = tick.tick() => {
                    let expired: Vec<_> = self.pending.iter().filter_map(|(&id, start)|
                        (start.elapsed() >= Duration::from_secs(10)).then_some(id)).collect();
                    for id in expired { self.reject(id); }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use network::network::types::{
        NetworkClientCertCheckMode, NetworkClientCertMode, NetworkClientInitOptions,
    };
    use std::{borrow::Cow, sync::mpsc as sync_mpsc};

    #[derive(Debug)]
    enum ClientEvent {
        Connected,
        Disconnected,
        Message(BackendToCommunity),
    }

    struct ClientEvents(sync_mpsc::Sender<ClientEvent>);

    #[async_trait]
    impl NetworkEventToGameEventGenerator for ClientEvents {
        async fn generate_from_binary(&self, _: Duration, _: &NetworkConnectionId, bytes: &[u8]) {
            let (message, _) =
                bincode::serde::decode_from_slice(bytes, bincode::config::standard()).unwrap();
            let _ = self.0.send(ClientEvent::Message(message));
        }
        async fn generate_from_network_event(
            &self,
            _: Duration,
            _: &NetworkConnectionId,
            event: &NetworkEvent,
        ) -> bool {
            match event {
                NetworkEvent::Connected { .. } => {
                    let _ = self.0.send(ClientEvent::Connected);
                }
                NetworkEvent::Disconnected(_) | NetworkEvent::ConnectingFailed(_) => {
                    let _ = self.0.send(ClientEvent::Disconnected);
                }
                _ => {}
            }
            false
        }
    }

    struct Client {
        network: QuinnNetwork,
        events: sync_mpsc::Receiver<ClientEvent>,
    }

    impl Client {
        fn new(info: &BackendServerInfo) -> Self {
            let (sender, events) = sync_mpsc::channel();
            let (cert, private_key) = create_certifified_keys();
            let (network, _) = QuinnNetwork::init_client(
                None,
                Arc::new(ClientEvents(sender)),
                &SteadyClock::start(),
                NetworkClientInitOptions::new(
                    NetworkClientCertCheckMode::CheckByPubKeyHash {
                        hash: Cow::Borrowed(&info.cert_hash),
                    },
                    NetworkClientCertMode::FromCertAndPrivateKey { cert, private_key },
                ),
                NetworkPlugins::default(),
                &info.addr.to_string(),
            )
            .unwrap();
            let client = Self { network, events };
            assert!(matches!(client.recv(), ClientEvent::Connected));
            client
        }
        fn recv(&self) -> ClientEvent {
            self.events.recv_timeout(Duration::from_secs(10)).unwrap()
        }
        fn send(&self, message: CommunityToBackend) {
            self.network
                .send_in_order_to_server(&message, NetworkInOrderChannel::Global);
        }
        fn authenticate(&self) {
            self.send(CommunityToBackend::Authenticate {
                password: "test-secret".into(),
                membership: BackendMembership { ids: [1].into() },
            });
            assert!(matches!(
                self.recv(),
                ClientEvent::Message(BackendToCommunity::Ready { id: 1 })
            ));
        }
    }

    #[test]
    fn quic_authentication_presence_and_disconnect() {
        let (mut server, info) = Server::new(
            "127.0.0.1:0",
            1,
            BackendMembership { ids: [1].into() },
            "test-secret".into(),
        )
        .unwrap();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let worker = std::thread::spawn(move || {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            runtime.block_on(async {
                tokio::select! { _ = server.run() => {}, _ = stopped => {} }
            });
        });

        for message in [
            CommunityToBackend::SetOnline {
                account_id: 42,
                online: true,
            },
            CommunityToBackend::Authenticate {
                password: "wrong".into(),
                membership: BackendMembership { ids: [1].into() },
            },
            CommunityToBackend::Authenticate {
                password: "test-secret".into(),
                membership: BackendMembership { ids: [1, 2].into() },
            },
        ] {
            let client = Client::new(&info);
            client.send(message);
            assert!(matches!(client.recv(), ClientEvent::Disconnected));
        }

        let watcher = Client::new(&info);
        watcher.authenticate();
        watcher.send(CommunityToBackend::Subscribe { account_id: 42 });
        assert!(matches!(
            watcher.recv(),
            ClientEvent::Message(BackendToCommunity::Online {
                account_id: 42,
                online: false
            })
        ));
        let publisher = Client::new(&info);
        publisher.authenticate();
        publisher.send(CommunityToBackend::SetOnline {
            account_id: 42,
            online: true,
        });
        assert!(matches!(
            watcher.recv(),
            ClientEvent::Message(BackendToCommunity::Online {
                account_id: 42,
                online: true
            })
        ));
        drop(publisher);
        assert!(matches!(
            watcher.recv(),
            ClientEvent::Message(BackendToCommunity::Online {
                account_id: 42,
                online: false
            })
        ));
        drop(watcher);
        stop.send(()).unwrap();
        worker.join().unwrap();
    }
}
