pub mod queries;
pub mod server;

use std::{sync::Arc, time::Duration};

use base::steady_clock::SteadyClock;
use clap::Parser;
use community::ServerInfo;
use community_server_shared::registration::Register;
use community_server_shared::registration::{RegisterServerAddress, Registration, client};
use network::network::{
    errors::KickType,
    packet_compressor::DefaultNetworkPacketCompressor,
    plugins::NetworkPlugins,
    quinn_network::QuinnNetworkAsync,
    types::{
        NetworkServerCertAndKey, NetworkServerCertMode, NetworkServerCertModeResult,
        NetworkServerInitOptions,
    },
    utils::create_certifified_keys,
};
use server::CommunityServer;
use sql::database::DatabaseDetails;
use tokio::sync::mpsc::channel;

#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// Password for community servers to register
    /// to the main server.
    #[arg(short, long)]
    register_password: String,
    /// Registry endpoints: ADDRESS#PUBLIC_KEY_HASH.
    #[arg(long)]
    register_servers: Vec<RegisterServerAddress>,
    /// Max clients allowed to connect to this
    /// instance.
    #[arg(short, long)]
    max_clients: u64,
    /// Should this server be ipv6, otherwise it
    /// is ipv4
    #[arg(short, long)]
    ipv6: bool,

    #[arg(long)]
    pub host: String,
    #[arg(long)]
    pub database_port: u16,
    #[arg(long)]
    pub database: String,
    #[arg(long)]
    pub username: String,
    #[arg(long)]
    pub password: String,
    #[arg(long)]
    pub ca_cert_path: String,
    #[arg(long)]
    pub connection_count: usize,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    env_logger::init();
    let args = Args::parse();

    let addr = if args.ipv6 { "[::]:0" } else { "0.0.0.0:0" };

    let (cert, private_key) = create_certifified_keys();

    let (sender, mut receiver) = channel(4096);

    let (network_server, cert, addr, _) = QuinnNetworkAsync::init_server(
        addr,
        Arc::new(
            CommunityServer::new(
                sender,
                DatabaseDetails {
                    host: args.host,
                    port: args.database_port,
                    database: args.database,
                    username: args.username,
                    password: args.password,
                    ca_cert_path: args.ca_cert_path,
                    connection_count: args.connection_count,
                },
            )
            .await?,
        ),
        NetworkServerCertMode::FromCertAndPrivateKey(Box::new(NetworkServerCertAndKey {
            cert,
            private_key,
        })),
        &SteadyClock::start(),
        NetworkServerInitOptions::new()
            .with_keep_alive(Duration::from_secs(60))
            .with_timeout(Duration::from_secs(120)),
        NetworkPlugins {
            connection_plugins: Default::default(),
            packet_plugins: Arc::new(vec![Arc::new(DefaultNetworkPacketCompressor::new())]),
        },
    )?;

    let register_info = Register {
        password: args.register_password,
        info: ServerInfo {
            cert_hash: match cert {
                NetworkServerCertModeResult::PubKeyHash { hash } => hash,
                NetworkServerCertModeResult::Cert { cert } => cert
                    .tbs_certificate
                    .subject_public_key_info
                    .fingerprint_bytes()?,
            },
            cur_load: 0,
            max_load: args.max_clients,
        },
        port: addr.port(),
    };

    for address in args.register_servers {
        tokio::spawn(client::run(
            address,
            Registration::Community(register_info.clone()),
        ));
    }

    tokio::select! {
        _ = network_server.accept() => {},
        _ = async {
            while let Some(ev) = receiver.recv().await {
                match ev {
                    server::Event::Kick(id) => {
                        network_server.kick(id, KickType::Kick(
                            "community server does not allow this connection, \
                            usually because the account is not valid".into(),
                        )).await;
                    }
                }
            }
        } => {},
    }
    network_server.close();
    Ok(())
}
