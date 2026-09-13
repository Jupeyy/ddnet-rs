//! Persistent server registration. Discovery remains HTTP.
use std::{net::SocketAddr, str::FromStr, time::Duration};

use base::hash::{Hash, decode_hash};
use serde::{Deserialize, Serialize};

use crate::backend::RegisterBackend;
use community::ServerInfo;

pub mod client;

pub const KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(10);
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(15);
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;

/// Registry endpoint and pinned public-key hash: `127.0.0.1:3003#<hex hash>`.
#[derive(Debug, Clone)]
pub struct RegisterServerAddress {
    pub addr: SocketAddr,
    pub cert_hash: Hash,
}

impl FromStr for RegisterServerAddress {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (addr, hash) = value
            .split_once('#')
            .ok_or("expected ADDRESS#PUBLIC_KEY_HASH")?;
        Ok(Self {
            addr: addr
                .parse()
                .map_err(|_| "invalid registry socket address")?,
            cert_hash: decode_hash(hash).ok_or("invalid registry public-key hash")?,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Registration {
    Community(Register),
    Backend(RegisterBackend),
}

/// Bincode standard encoding over the global reliable ordered channel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ToRegister {
    Register(Registration),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FromRegister {
    Registered,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Register {
    pub password: String,
    pub info: ServerInfo,
    pub port: u16,
}
