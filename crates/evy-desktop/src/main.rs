//! `evy`: CLI → `HostConfig` → `Engine::start` → window → event pump (owner: Task 11).
//!
//! Wave 0 state: the CLI is final and `--print-id` works; the window and engine wiring are
//! not done yet.

use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use evy_host::config::{HostConfig, host_id, parse_peer_addr};
use evy_host::runtime::RuntimeKind;

#[derive(Debug, Parser)]
#[command(name = "evy", version, about = "EVY desktop host")]
struct Cli {
    /// Data directory (default: ~/Library/Application Support/EVY/default).
    #[arg(long, env = "EVY_DATA_DIR")]
    data_dir: Option<PathBuf>,
    /// Display name of this host (window title, shown to peers).
    #[arg(long, default_value = "EVY")]
    name: String,
    /// Allowlist a peer host ID (repeatable).
    #[arg(long = "peer", value_name = "HOST_ID")]
    peers: Vec<String>,
    /// Static peer address, `<host id>=<ip:port>` (repeatable).
    #[arg(long = "peer-addr", value_name = "ID=ADDR", value_parser = parse_peer_addr)]
    peer_addrs: Vec<(String, std::net::SocketAddr)>,
    /// Runtime to start with (saved as the selection).
    #[arg(long, value_parser = parse_runtime)]
    runtime: Option<RuntimeKind>,
    /// No relays and no n0 DNS: mDNS and static addresses only.
    #[arg(long)]
    no_relay: bool,
    /// Open in native macOS full screen.
    #[arg(long)]
    fullscreen: bool,
    /// Create the key if needed, print the host ID and exit.
    #[arg(long)]
    print_id: bool,
}

fn parse_runtime(s: &str) -> Result<RuntimeKind> {
    s.parse()
}

impl Cli {
    fn host_config(&self) -> HostConfig {
        let mut config = HostConfig::new(
            self.name.clone(),
            self.data_dir
                .clone()
                .unwrap_or_else(HostConfig::default_data_dir),
        );
        config.peers = self.peers.clone();
        for (id, addr) in &self.peer_addrs {
            config.peer_addrs.entry(id.clone()).or_default().push(*addr);
        }
        config.runtime = self.runtime;
        config.no_relay = self.no_relay;
        config
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let config = cli.host_config();
    if cli.print_id {
        let key = config.layout().load_or_create_secret_key()?;
        println!("{}", host_id(&key));
        return Ok(());
    }
    // stub: Task 11 replaces this with the tokio runtime, Engine::start and the GPUI window
    // (honouring `cli.fullscreen`).
    anyhow::bail!(
        "the EVY window is not wired yet (Task 11); fullscreen={}, config: {config:?}",
        cli.fullscreen
    )
}
