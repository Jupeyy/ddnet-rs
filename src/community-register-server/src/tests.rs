use super::*;
use community::ServerInfo;
use community_server_shared::registration::Register;
use community_server_shared::{
    backend::{BackendMembership, RegisterBackend},
    registration::{RegisterServerAddress, Registration, client},
};
use network::network::{
    connections::NetworkConnectionIdCounter,
    types::{
        NetworkClientCertCheckMode, NetworkClientCertMode, NetworkClientInitOptions,
        NetworkServerCertAndKey,
    },
    utils::create_certifified_keys,
};
use std::borrow::Cow;

fn membership() -> BackendMembership {
    BackendMembership { ids: [1, 2].into() }
}

fn community_registration() -> Registration {
    Registration::Community(Register {
        password: "secret".into(),
        info: ServerInfo {
            cert_hash: [1; 32],
            cur_load: 2,
            max_load: 10,
        },
        port: 8303,
    })
}

fn backend_registration() -> Registration {
    Registration::Backend(RegisterBackend {
        password: "secret".into(),
        id: 1,
        membership: membership(),
        port: 3010,
        cert_hash: [2; 32],
    })
}

#[test]
fn registered_peers_remain_until_network_disconnect() {
    let mut state = RegistryState::new("secret".into(), membership());
    let ids = NetworkConnectionIdCounter::default();
    let community = ids.get_next(0);
    let backend = ids.get_next(0);
    let now = Instant::now();
    let addr = "127.0.0.1:9999".parse().unwrap();
    state.connected(community, addr, now);
    state.connected(backend, addr, now);
    state
        .register(community, community_registration(), now)
        .unwrap();
    state
        .register(backend, backend_registration(), now)
        .unwrap();
    assert!(
        state
            .expire_unregistered(now + IDLE_TIMEOUT - Duration::from_nanos(1))
            .is_empty()
    );
    assert!(state.expire_unregistered(now + IDLE_TIMEOUT).is_empty());
    state.disconnected(backend);
    assert_eq!(state.info().servers.len(), 1);
    assert!(state.backend_info().servers.is_empty());
    assert_eq!(state.backend_info().membership, membership());
    state.disconnected(community);
    assert!(state.info().servers.is_empty());
}

#[test]
fn stale_disconnect_cannot_remove_replacement_for_either_server_type() {
    for registration in [community_registration(), backend_registration()] {
        let mut state = RegistryState::new("secret".into(), membership());
        let ids = NetworkConnectionIdCounter::default();
        let old = ids.get_next(0);
        let new = ids.get_next(0);
        let now = Instant::now();
        let addr = "127.0.0.1:9999".parse().unwrap();
        state.connected(old, addr, now);
        state.connected(new, addr, now);
        state.register(old, registration.clone(), now).unwrap();
        assert_eq!(state.register(new, registration, now).unwrap(), Some(old));
        state.disconnected(old);
        assert_eq!(
            state.info().servers.len() + state.backend_info().servers.len(),
            1
        );
        state.disconnected(new);
        assert!(state.info().servers.is_empty());
        assert!(state.backend_info().servers.is_empty());
    }
}

#[test]
fn unregistered_peers_must_register_before_deadline() {
    let mut state = RegistryState::new("secret".into(), membership());
    let id = NetworkConnectionIdCounter::default().get_next(0);
    let now = Instant::now();
    state.connected(id, "127.0.0.1:9999".parse().unwrap(), now);
    assert!(
        state
            .register(id, community_registration(), now + IDLE_TIMEOUT)
            .is_err()
    );
    assert_eq!(state.expire_unregistered(now + IDLE_TIMEOUT), [id]);
    assert!(state.info().servers.is_empty());
}

enum ClientEvent {
    Connected,
    Closed,
    Message(FromRegister),
}
struct ClientEvents(mpsc::Sender<ClientEvent>);

#[async_trait]
impl NetworkEventToGameEventGenerator for ClientEvents {
    async fn generate_from_binary(&self, _: Duration, _: &NetworkConnectionId, bytes: &[u8]) {
        let (message, _) =
            bincode::serde::decode_from_slice(bytes, bincode::config::standard()).unwrap();
        let _ = self.0.send(ClientEvent::Message(message)).await;
    }
    async fn generate_from_network_event(
        &self,
        _: Duration,
        _: &NetworkConnectionId,
        event: &NetworkEvent,
    ) -> bool {
        let event = match event {
            NetworkEvent::Connected { .. } => ClientEvent::Connected,
            NetworkEvent::Disconnected(_) | NetworkEvent::ConnectingFailed(_) => {
                ClientEvent::Closed
            }
            _ => return false,
        };
        let _ = self.0.send(event).await;
        false
    }
}

struct TestClient {
    network: QuinnNetworkAsync,
    id: NetworkConnectionId,
    events: mpsc::Receiver<ClientEvent>,
}

impl TestClient {
    async fn new(address: &RegisterServerAddress) -> Self {
        let (sender, events) = mpsc::channel(64);
        let (cert, private_key) = create_certifified_keys();
        let (network, _) = QuinnNetworkAsync::init_client(
            "127.0.0.1:0".parse().unwrap(),
            Arc::new(ClientEvents(sender)),
            &SteadyClock::start(),
            NetworkClientInitOptions::new(
                NetworkClientCertCheckMode::CheckByPubKeyHash {
                    hash: Cow::Borrowed(&address.cert_hash),
                },
                NetworkClientCertMode::FromCertAndPrivateKey { cert, private_key },
            )
            .with_timeout(IDLE_TIMEOUT),
            NetworkPlugins::default(),
        )
        .unwrap();
        let id = network.connect_to(address.addr).await.unwrap();
        let mut client = Self {
            network,
            id,
            events,
        };
        assert!(matches!(client.recv().await, ClientEvent::Connected));
        client
    }
    async fn recv(&mut self) -> ClientEvent {
        tokio::time::timeout(Duration::from_secs(3), self.events.recv())
            .await
            .unwrap()
            .unwrap()
    }
    async fn send(&self, message: ToRegister) {
        self.network
            .send_in_order_to(&message, &self.id, NetworkInOrderChannel::Global)
            .await
            .unwrap();
    }
}
impl Drop for TestClient {
    fn drop(&mut self) {
        self.network.close();
    }
}

fn start_server(
    state: Arc<RwLock<RegistryState>>,
    cert: NetworkServerCertMode,
    addr: SocketAddr,
) -> (tokio::task::JoinHandle<()>, RegisterServerAddress) {
    let (mut server, addr, cert_hash) = RegisterServer::new(addr, state, cert).unwrap();
    (
        tokio::spawn(async move { server.run().await }),
        RegisterServerAddress { addr, cert_hash },
    )
}

async fn wait_for(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

fn cert_mode() -> NetworkServerCertMode {
    let (cert, private_key) = create_certifified_keys();
    NetworkServerCertMode::FromCertAndPrivateKey(Box::new(NetworkServerCertAndKey {
        cert,
        private_key,
    }))
}

#[tokio::test]
async fn transport_timeout_removes_an_unreachable_registration() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let state = Arc::new(RwLock::new(RegistryState::new(
        "secret".into(),
        membership(),
    )));
    let (task, address) = start_server(state.clone(), cert_mode(), "127.0.0.1:0".parse().unwrap());
    let proxy = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let proxy_address = RegisterServerAddress {
        addr: proxy.local_addr().unwrap(),
        cert_hash: address.cert_hash,
    };
    let forwarding = Arc::new(AtomicBool::new(true));
    let enabled = forwarding.clone();
    let relay = tokio::spawn(async move {
        let mut client_addr = None;
        let mut bytes = vec![0; 65536];
        loop {
            let (len, from) = proxy.recv_from(&mut bytes).await.unwrap();
            if !enabled.load(Ordering::Relaxed) {
                continue;
            }
            let destination = if from == address.addr {
                client_addr.unwrap()
            } else {
                client_addr = Some(from);
                address.addr
            };
            proxy.send_to(&bytes[..len], destination).await.unwrap();
        }
    });
    let mut client = TestClient::new(&proxy_address).await;
    client
        .send(ToRegister::Register(backend_registration()))
        .await;
    assert!(matches!(
        client.recv().await,
        ClientEvent::Message(FromRegister::Registered)
    ));
    // Blackhole traffic while leaving both sockets open: only QUIC can detect this.
    forwarding.store(false, Ordering::Relaxed);
    tokio::time::timeout(IDLE_TIMEOUT + Duration::from_secs(5), async {
        while !state.read().unwrap().backend_info().servers.is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        state.read().unwrap().backend_info().membership,
        membership()
    );
    relay.abort();
    task.abort();
    let _ = relay.await;
    let _ = task.await;
}

#[tokio::test]
async fn async_registration_authentication_and_disconnect() {
    let state = Arc::new(RwLock::new(RegistryState::new(
        "secret".into(),
        membership(),
    )));
    let (task, address) = start_server(state.clone(), cert_mode(), "127.0.0.1:0".parse().unwrap());
    for invalid in [
        ToRegister::Register(Registration::Community(Register {
            password: "wrong".into(),
            info: ServerInfo {
                cert_hash: [0; 32],
                cur_load: 0,
                max_load: 1,
            },
            port: 8303,
        })),
        ToRegister::Register(Registration::Backend(RegisterBackend {
            password: "secret".into(),
            id: 1,
            membership: BackendMembership { ids: [1].into() },
            port: 3010,
            cert_hash: [0; 32],
        })),
    ] {
        let mut client = TestClient::new(&address).await;
        client.send(invalid).await;
        assert!(matches!(client.recv().await, ClientEvent::Closed));
    }
    for registration in [community_registration(), backend_registration()] {
        let mut client = TestClient::new(&address).await;
        client.send(ToRegister::Register(registration)).await;
        assert!(matches!(
            client.recv().await,
            ClientEvent::Message(FromRegister::Registered)
        ));
        assert_eq!(
            state.read().unwrap().info().servers.len()
                + state.read().unwrap().backend_info().servers.len(),
            1
        );
        drop(client);
        wait_for(|| {
            state.read().unwrap().info().servers.is_empty()
                && state.read().unwrap().backend_info().servers.is_empty()
        })
        .await;
    }
    task.abort();
    let _ = task.await;
}

#[tokio::test]
async fn transport_keep_alive_preserves_silent_registrations_and_clients_reconnect() {
    let state = Arc::new(RwLock::new(RegistryState::new(
        "secret".into(),
        membership(),
    )));
    let cert = cert_mode();
    let (task, address) = start_server(state.clone(), cert.clone(), "127.0.0.1:0".parse().unwrap());
    let community = tokio::spawn(client::run(address.clone(), community_registration()));
    let backend = tokio::spawn(client::run(address.clone(), backend_registration()));
    let mut idle = TestClient::new(&address).await;
    let mut registration = match backend_registration() {
        Registration::Backend(q) => q,
        _ => unreachable!(),
    };
    registration.id = 2;
    idle.send(ToRegister::Register(Registration::Backend(registration)))
        .await;
    assert!(matches!(
        idle.recv().await,
        ClientEvent::Message(FromRegister::Registered)
    ));
    wait_for(|| {
        state.read().unwrap().info().servers.len() == 1
            && state.read().unwrap().backend_info().servers.len() == 2
    })
    .await;

    // Transport keep-alives remain enabled, but no application ping is sent.
    tokio::time::sleep(IDLE_TIMEOUT + Duration::from_millis(300)).await;
    assert!(idle.events.try_recv().is_err());
    assert_eq!(state.read().unwrap().backend_info().servers.len(), 2);
    drop(idle);
    wait_for(|| state.read().unwrap().backend_info().servers.len() == 1).await;
    assert_eq!(state.read().unwrap().info().servers.len(), 1);
    assert_eq!(state.read().unwrap().backend_info().servers.len(), 1);
    assert_eq!(
        state.read().unwrap().backend_info().membership,
        membership()
    );

    task.abort();
    let _ = task.await;
    let restored = Arc::new(RwLock::new(RegistryState::new(
        "secret".into(),
        membership(),
    )));
    // QUIC retains the UDP socket briefly while closed connections drain.
    let mut restarted = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match RegisterServer::new(address.addr, restored.clone(), cert.clone()) {
                Ok((server, _, _)) => break server,
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
    })
    .await
    .unwrap();
    let task = tokio::spawn(async move { restarted.run().await });
    wait_for(|| {
        restored.read().unwrap().info().servers.len() == 1
            && restored.read().unwrap().backend_info().servers.len() == 1
    })
    .await;
    community.abort();
    backend.abort();
    let _ = community.await;
    let _ = backend.await;
    wait_for(|| {
        restored.read().unwrap().info().servers.is_empty()
            && restored.read().unwrap().backend_info().servers.is_empty()
    })
    .await;
    task.abort();
    let _ = task.await;
}
