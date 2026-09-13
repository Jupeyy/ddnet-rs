use std::net::SocketAddr;

use clap::Parser;
use community_backend_server::server::Server;
use community_server_shared::backend::{BackendId, BackendMembership, RegisterBackend};
use community_server_shared::registration::{RegisterServerAddress, Registration, client};

#[derive(Parser)]
#[command(about = "Shared account state and coordination for community servers")]
struct Args {
    #[arg(long, default_value = "127.0.0.1:3010")]
    listen: SocketAddr,
    /// Stable ID of this backend instance.
    #[arg(long)]
    id: BackendId,
    /// Complete, fixed membership, identical on every backend and registry.
    #[arg(long, value_delimiter = ',', required = true)]
    backend_ids: Vec<BackendId>,
    /// Shared secret for trusted community-server connections.
    #[arg(long)]
    password: String,
    /// Registry endpoints: ADDRESS#PUBLIC_KEY_HASH.
    #[arg(long, required = true)]
    register_servers: Vec<RegisterServerAddress>,
    #[arg(long)]
    register_password: String,
}

fn main() -> anyhow::Result<()> {
    env_logger::init();
    let args = Args::parse();
    let membership = BackendMembership {
        ids: args.backend_ids.into_iter().collect(),
    };
    let (mut server, info) = Server::new(
        &args.listen.to_string(),
        args.id,
        membership.clone(),
        args.password,
    )?;
    let registration = RegisterBackend {
        password: args.register_password,
        id: args.id,
        membership,
        port: info.addr.port(),
        cert_hash: info.cert_hash,
    };
    log::info!("Community backend {} listening on {}", args.id, info.addr);
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async {
        for address in args.register_servers {
            tokio::spawn(client::run(
                address,
                Registration::Backend(registration.clone()),
            ));
        }
        // Keep Server outside the async block's ownership: its network runtime
        // must be dropped in synchronous code.
        server.run().await;
        Ok::<_, anyhow::Error>(())
    })
}
