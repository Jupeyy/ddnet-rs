pub mod state;

#[cfg(test)]
mod tests;

use std::{
    net::SocketAddr,
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use base::{hash::Hash, steady_clock::SteadyClock};
use community_server_shared::registration::{
    FromRegister, IDLE_TIMEOUT, KEEP_ALIVE_INTERVAL, MAX_MESSAGE_BYTES, ToRegister,
};
use network::network::{
    connection::NetworkConnectionId,
    errors::KickType,
    event::NetworkEvent,
    event_generator::NetworkEventToGameEventGenerator,
    plugins::NetworkPlugins,
    quinn_network::QuinnNetworkAsync,
    types::{
        NetworkInOrderChannel, NetworkServerCertMode, NetworkServerCertModeResult,
        NetworkServerInitOptions,
    },
};
use state::RegistryState;
use tokio::sync::mpsc;

enum Event {
    Connected(NetworkConnectionId, SocketAddr),
    Disconnected(NetworkConnectionId),
    Message(NetworkConnectionId, ToRegister),
    Invalid(NetworkConnectionId),
}

struct Events(mpsc::Sender<Event>);

#[async_trait]
impl NetworkEventToGameEventGenerator for Events {
    async fn generate_from_binary(&self, _: Duration, id: &NetworkConnectionId, bytes: &[u8]) {
        let message = if bytes.len() <= MAX_MESSAGE_BYTES {
            bincode::serde::decode_from_slice::<ToRegister, _>(
                bytes,
                bincode::config::standard().with_limit::<MAX_MESSAGE_BYTES>(),
            )
            .ok()
            .filter(|(_, size)| *size == bytes.len())
            .map(|(message, _)| message)
        } else {
            None
        };
        let _ = self
            .0
            .send(message.map_or(Event::Invalid(*id), |message| Event::Message(*id, message)))
            .await;
    }
    async fn generate_from_network_event(
        &self,
        _: Duration,
        id: &NetworkConnectionId,
        event: &NetworkEvent,
    ) -> bool {
        let event = match event {
            NetworkEvent::Connected { addr, .. } => Event::Connected(*id, *addr),
            NetworkEvent::Disconnected(_) => Event::Disconnected(*id),
            _ => return false,
        };
        let _ = self.0.send(event).await;
        false
    }
}

pub struct RegisterServer {
    network: QuinnNetworkAsync,
    receiver: mpsc::Receiver<Event>,
    state: Arc<RwLock<RegistryState>>,
}

impl RegisterServer {
    pub fn new(
        addr: SocketAddr,
        state: Arc<RwLock<RegistryState>>,
        cert: NetworkServerCertMode,
    ) -> anyhow::Result<(Self, SocketAddr, Hash)> {
        let (sender, receiver) = mpsc::channel(4096);
        let (network, cert, addr, _) = QuinnNetworkAsync::init_server(
            &addr.to_string(),
            Arc::new(Events(sender)),
            cert,
            &SteadyClock::start(),
            NetworkServerInitOptions::new()
                .with_keep_alive(KEEP_ALIVE_INTERVAL)
                .with_timeout(IDLE_TIMEOUT),
            NetworkPlugins::default(),
        )?;
        let hash = match cert {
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
            },
            addr,
            hash,
        ))
    }

    pub async fn run(&mut self) {
        let network = &self.network;
        let state = &self.state;
        let receiver = &mut self.receiver;
        tokio::select! {
            _ = network.accept() => {},
            _ = async {
                let mut tick = tokio::time::interval(Duration::from_millis(100));
                loop {
                    tokio::select! {
                        event = receiver.recv() => {
                            let Some(event) = event else { break };
                            let mut kick = None;
                            let mut response = None;
                            {
                                let mut state = state.write().unwrap();
                                let now = Instant::now();
                                match event {
                                    Event::Connected(id, addr) => state.connected(id, addr, now),
                                    Event::Disconnected(id) => state.disconnected(id),
                                    Event::Invalid(id) => kick = Some(id),
                                    Event::Message(id, ToRegister::Register(registration)) => {
                                        match state.register(id, registration, now) {
                                            Ok(old) => { kick = old; response = Some((id, FromRegister::Registered)); }
                                            Err(_) => kick = Some(id),
                                        }
                                    }
                                }
                                if let Some(id) = kick { state.disconnected(id); }
                            }
                            if let Some(id) = kick { network.kick(id, KickType::Kick("registration rejected or replaced".into())).await; }
                            if let Some((id, response)) = response {
                                let _ = network.send_in_order_to(&response, &id, NetworkInOrderChannel::Global).await;
                            }
                        }
                        _ = tick.tick() => {
                            let expired = state.write().unwrap().expire_unregistered(Instant::now());
                            for id in expired { network.kick(id, KickType::Kick("registration not received within 15 seconds".into())).await; }
                        }
                    }
                }
            } => {},
        }
    }
}

impl Drop for RegisterServer {
    fn drop(&mut self) {
        self.network.close();
    }
}
