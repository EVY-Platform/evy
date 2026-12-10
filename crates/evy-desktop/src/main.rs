//! `evy`: CLI → `HostConfig` → `Engine::start` → window → event pump.
//!
//! - The engine runs on a tokio runtime that lives for the whole process; GPUI owns the main
//!   thread. The window talks to the engine only through the `EngineHandle`.
//! - Quitting: Cmd-Q, closing the last window, SIGINT and SIGTERM all go through
//!   `AppView::begin_shutdown`: `Command::Shutdown`, "Closing…", wait for the engine's `done`
//!   (capped), then quit. The `commands` sender stays alive until then (dropping every sender
//!   counts as host death).
//! - If the engine cannot start (for example the data dir is locked by another instance), print
//!   why and exit non-zero instead of opening a window.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::Result;
use clap::Parser;
use evy_host::config::{HostConfig, host_id, parse_peer_addr};
use evy_host::engine::Engine;
use evy_host::runtime::RuntimeKind;
use tokio::sync::mpsc;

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
    /// Static peer address, `<host id>=<ip:port>` (repeatable). Also allowlists that peer.
    #[arg(long = "peer-addr", value_name = "ID=ADDR", value_parser = parse_peer_addr)]
    peer_addrs: Vec<(String, std::net::SocketAddr)>,
    /// Bind sync to this fixed UDP port on all interfaces (default: an ephemeral port).
    #[arg(long, value_name = "PORT")]
    sync_port: Option<u16>,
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
            // A static address only helps an allowlisted peer.
            if !config.peers.contains(id) {
                config.peers.push(id.clone());
            }
        }
        config.runtime = self.runtime;
        config.no_relay = self.no_relay;
        config.sync_bind = self
            .sync_port
            .map(|port| SocketAddr::from(([0, 0, 0, 0], port)));
        config
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let config = cli.host_config();
    if cli.print_id {
        return match config.layout().load_or_create_secret_key() {
            Ok(key) => {
                println!("{}", host_id(&key));
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("evy: cannot read the host key: {e:#}");
                ExitCode::FAILURE
            }
        };
    }

    // tokio runs on its own worker threads for the whole process; GPUI owns the main thread.
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .thread_name("evy-tokio")
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("evy: cannot start the async runtime: {e}");
            return ExitCode::FAILURE;
        }
    };

    let handle = {
        let _enter = runtime.enter();
        match Engine::start(config.clone()) {
            Ok(handle) => handle,
            Err(e) => {
                eprintln!(
                    "evy: could not start host {:?} in {}: {e:#}",
                    config.name,
                    config.data_dir.display()
                );
                return ExitCode::FAILURE;
            }
        }
    };
    eprintln!(
        "evy: host {} ({}) started; log at {}",
        config.name,
        handle.snapshot.borrow().host_id,
        config.layout().host_log().display()
    );
    // Held until the process ends, so the engine never sees "every sender dropped" (host death)
    // before it has finished a graceful shutdown.
    let keep_alive = handle.commands.clone();

    // SIGINT / SIGTERM → the window's graceful shutdown path.
    let (signal_tx, mut signal_rx) = mpsc::unbounded_channel::<&'static str>();
    runtime.spawn(async move {
        use tokio::signal::unix::{SignalKind, signal};
        let (Ok(mut int), Ok(mut term)) = (
            signal(SignalKind::interrupt()),
            signal(SignalKind::terminate()),
        ) else {
            eprintln!("evy: cannot install signal handlers");
            return;
        };
        loop {
            let name = tokio::select! {
                _ = int.recv() => "SIGINT",
                _ = term.recv() => "SIGTERM",
            };
            if signal_tx.send(name).is_err() {
                break;
            }
        }
    });

    let name = config.name.clone();
    let fullscreen = cli.fullscreen;
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .with_quit_mode(gpui::QuitMode::LastWindowClosed)
        .run(move |cx| {
            evy_desktop::init(cx);
            let opening = evy_desktop::open_main_window(handle, &name, fullscreen, cx);
            cx.spawn(async move |cx| {
                let view = match opening.await {
                    Ok((_, view)) => view,
                    Err(e) => {
                        // The handle was dropped with the failed window: the engine stops.
                        eprintln!("evy: could not open the window: {e:#}");
                        cx.update(|cx| cx.quit());
                        return;
                    }
                };
                while let Some(signal) = signal_rx.recv().await {
                    eprintln!("evy: {signal}: shutting down");
                    view.update(cx, |view, cx| view.begin_shutdown(cx));
                }
            })
            .detach();
            cx.activate(true);
        });

    // Only reached if GPUI returns from its loop instead of exiting the process.
    drop(keep_alive);
    runtime.shutdown_timeout(Duration::from_secs(2));
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_maps_to_host_config() {
        let id = "a".repeat(64);
        let cli = Cli::parse_from([
            "evy",
            "--name",
            "B",
            "--data-dir",
            "target/dev-hosts/b",
            "--runtime",
            "hermes",
            "--sync-port",
            "47102",
            "--peer-addr",
            &format!("{id}=127.0.0.1:47101"),
            "--no-relay",
        ]);
        let config = cli.host_config();
        assert_eq!(config.name, "B");
        assert_eq!(config.data_dir, PathBuf::from("target/dev-hosts/b"));
        assert_eq!(config.runtime, Some(RuntimeKind::Hermes));
        assert_eq!(config.sync_bind, Some("0.0.0.0:47102".parse().unwrap()));
        assert_eq!(config.peers, vec![id.clone()]);
        assert_eq!(
            config.peer_addrs[&id],
            vec!["127.0.0.1:47101".parse::<SocketAddr>().unwrap()]
        );
        assert!(config.no_relay);

        let plain = Cli::parse_from(["evy"]).host_config();
        assert_eq!(plain.sync_bind, None);
        assert!(plain.peers.is_empty());
    }
}
