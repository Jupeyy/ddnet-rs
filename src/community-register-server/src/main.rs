use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, RwLock},
};

use axum::{Json, Router};
use base::hash::fmt_hash;
use clap::Parser;
use community_register_server::{RegisterServer, state::RegistryState};
use community_server_shared::backend::BackendMembership;
use network::network::{
    types::{NetworkServerCertAndKey, NetworkServerCertMode},
    utils::{certified_keys_from_pem, create_certifified_keys},
};
use tower_http::trace::TraceLayer;

#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// HTTP discovery port (GET /info and GET /backend-info).
    #[arg(short, long, default_value_t = 3003)]
    port: u16,
    /// UDP address for persistent QUIC registration connections.
    #[arg(long, default_value = "127.0.0.1:3003")]
    network_listen: SocketAddr,
    #[arg(short, long)]
    register_password: String,
    /// Fixed backend membership, retained when a backend disconnects.
    #[arg(long, value_delimiter = ',')]
    backend_ids: Vec<u64>,
    /// Ed25519 PKCS#8 PEM key; keeps the registry public-key pin stable across restarts.
    #[arg(long)]
    private_key_file: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    env_logger::init();
    let args = Args::parse();
    let state = Arc::new(RwLock::new(RegistryState::new(
        args.register_password,
        BackendMembership {
            ids: args.backend_ids.into_iter().collect(),
        },
    )));
    let (cert, private_key) = match args.private_key_file {
        Some(path) => certified_keys_from_pem(&tokio::fs::read_to_string(path).await?)?,
        None => create_certifified_keys(),
    };
    let (mut server, addr, hash) = RegisterServer::new(
        args.network_listen,
        state.clone(),
        NetworkServerCertMode::FromCertAndPrivateKey(Box::new(NetworkServerCertAndKey {
            cert,
            private_key,
        })),
    )?;
    log::info!("Registration endpoint: {addr}#{}", fmt_hash(&hash));
    let communities = state.clone();
    let backends = state;
    let app = Router::new()
        .route(
            "/info",
            axum::routing::get(move || {
                let state = communities.clone();
                async move { Json(state.read().unwrap().info()) }
            }),
        )
        .route(
            "/backend-info",
            axum::routing::get(move || {
                let state = backends.clone();
                async move { Json(state.read().unwrap().backend_info()) }
            }),
        );
    let listener =
        tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], args.port))).await?;
    tokio::select! {
        result = axum::serve(listener, app.layer(TraceLayer::new_for_http())).into_future() => result?,
        _ = server.run() => {},
    }
    Ok(())
}
