use std::{borrow::Cow, sync::Arc, time::Duration};

use async_trait::async_trait;
use base::steady_clock::SteadyClock;
use network::network::{
    connection::NetworkConnectionId,
    event::NetworkEvent,
    event_generator::NetworkEventToGameEventGenerator,
    plugins::NetworkPlugins,
    quinn_network::QuinnNetworkAsync,
    types::{
        NetworkClientCertCheckMode, NetworkClientCertMode, NetworkClientInitOptions,
        NetworkInOrderChannel,
    },
    utils::create_certifified_keys,
};
use tokio::sync::mpsc;

use super::{
    FromRegister, IDLE_TIMEOUT, MAX_MESSAGE_BYTES, RegisterServerAddress, Registration, ToRegister,
};

enum Event {
    Connected,
    Closed,
    Message(FromRegister),
}
struct Events(mpsc::Sender<Event>);

#[async_trait]
impl NetworkEventToGameEventGenerator for Events {
    async fn generate_from_binary(&self, _: Duration, _: &NetworkConnectionId, bytes: &[u8]) {
        let event = bincode::serde::decode_from_slice::<FromRegister, _>(
            bytes,
            bincode::config::standard().with_limit::<MAX_MESSAGE_BYTES>(),
        )
        .ok()
        .filter(|(_, size)| *size == bytes.len())
        .map_or(Event::Closed, |(message, _)| Event::Message(message));
        let _ = self.0.send(event).await;
    }
    async fn generate_from_network_event(
        &self,
        _: Duration,
        _: &NetworkConnectionId,
        event: &NetworkEvent,
    ) -> bool {
        let event = match event {
            NetworkEvent::Connected { .. } => Event::Connected,
            NetworkEvent::Disconnected(_) | NetworkEvent::ConnectingFailed(_) => Event::Closed,
            _ => return false,
        };
        let _ = self.0.send(event).await;
        false
    }
}

/// Ensure cancelled registration tasks also close their connections.
struct Connection(QuinnNetworkAsync);
impl Drop for Connection {
    fn drop(&mut self) {
        self.0.close();
    }
}

async fn connected(
    address: &RegisterServerAddress,
    registration: &Registration,
) -> anyhow::Result<()> {
    let (sender, mut receiver) = mpsc::channel(64);
    let (cert, private_key) = create_certifified_keys();
    let (network, _) = QuinnNetworkAsync::init_client(
        if address.addr.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        }
        .parse()?,
        Arc::new(Events(sender)),
        &SteadyClock::start(),
        NetworkClientInitOptions::new(
            NetworkClientCertCheckMode::CheckByPubKeyHash {
                hash: Cow::Borrowed(&address.cert_hash),
            },
            NetworkClientCertMode::FromCertAndPrivateKey { cert, private_key },
        )
        .with_timeout(IDLE_TIMEOUT),
        NetworkPlugins::default(),
    )?;
    let connection = Connection(network);
    let id = connection.0.connect_to(address.addr).await?;
    anyhow::ensure!(
        matches!(
            tokio::time::timeout(IDLE_TIMEOUT, receiver.recv()).await?,
            Some(Event::Connected)
        ),
        "registry connection failed"
    );
    connection
        .0
        .send_in_order_to(
            &ToRegister::Register(registration.clone()),
            &id,
            NetworkInOrderChannel::Global,
        )
        .await?;
    anyhow::ensure!(
        matches!(
            tokio::time::timeout(IDLE_TIMEOUT, receiver.recv()).await?,
            Some(Event::Message(FromRegister::Registered))
        ),
        "registry rejected registration"
    );

    // The network keeps the connection alive and reports transport timeouts.
    let _ = receiver.recv().await;
    anyhow::bail!("registry connection closed or sent an unexpected message")
}

/// Maintain one registration connection, replaying registration after reconnect.
/// Spawn one task per registry endpoint. Cancelling the task closes its connection.
pub async fn run(address: RegisterServerAddress, registration: Registration) {
    loop {
        if let Err(err) = connected(&address, &registration).await {
            log::warn!("Registration connection to {} failed: {err}", address.addr);
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}
