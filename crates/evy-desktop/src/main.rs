//! `evy`: CLI → `HostConfig` → `Engine::start` → window → event pump.
//!
//! - The engine runs on a tokio runtime that lives for the whole process; GPUI owns the main
//!   thread. The window talks to the engine only through the `EngineHandle`.
//! - Quitting: the quit shortcut, closing the last window, SIGINT and SIGTERM all go through
//!   `AppView::begin_shutdown`: `Command::Shutdown`, "Closing…", wait for the engine's `done`
//!   (capped), then quit.
//! - Configuration: CLI flags win over the allowlisted environment (`config/env.json`), which
//!   wins over the packaged defaults. The environment is read once, here. Desktop settings
//!   (`config/desktop.json`: window, theme, formats, this runtime's threads) come from
//!   `evy_desktop::settings`.
//! - If the configuration is invalid, or the engine cannot start (for example the data dir is
//!   locked by another instance), print why and exit non-zero instead of opening a window.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context as _, Result};
use clap::Parser;
use evy_contracts::runtime_names::{BrowserTarget, RuntimeKind};
use evy_host::config::{Environment, HostConfig, Settings, host_id, parse_peer_addr};
use evy_host::engine::Engine;
use tokio::sync::mpsc;

#[derive(Debug, Parser)]
#[command(name = "evy", version, about = "EVY desktop host")]
struct Cli {
    /// Data directory (default: `EVY_DATA_DIR`, else the per-user data directory).
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// Display name of this host (window title, shown to peers; default: EVY).
    #[arg(long)]
    name: Option<String>,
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
    /// Open in native full screen.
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
    /// Flags over `settings` (already the environment over the packaged defaults).
    fn host_config(&self, settings: Settings) -> HostConfig {
        let name = self
            .name
            .clone()
            .unwrap_or_else(|| settings.host().name().to_owned());
        let data_dir = self
            .data_dir
            .clone()
            .unwrap_or_else(|| settings.host().data_dir().to_path_buf());
        let sync_bind = self.sync_port.map(|port| settings.fixed_sync_bind(port));
        let mut config =
            HostConfig::new(name, data_dir, BrowserTarget::Owners).with_settings(settings);
        config.peers.clone_from(&self.peers);
        for (id, addr) in &self.peer_addrs {
            config.peer_addrs.entry(id.clone()).or_default().push(*addr);
            // A static address only helps an allowlisted peer.
            if !config.peers.contains(id) {
                config.peers.push(id.clone());
            }
        }
        config.runtime = self.runtime;
        config.no_relay = self.no_relay;
        config.sync_bind = sync_bind;
        config
    }
}

fn main() -> ExitCode {
    match run(&Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("evy: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: &Cli) -> Result<()> {
    let settings =
        Settings::resolve(&Environment::from_process()).context("invalid configuration")?;
    let config = cli.host_config(settings);
    let desktop = evy_desktop::settings::desktop();
    if cli.print_id {
        let key = config
            .layout()
            .load_or_create_secret_key()
            .context("cannot read the host key")?;
        println!("{}", host_id(&key));
        return Ok(());
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(desktop.engine_runtime.worker_threads)
        .thread_name(desktop.engine_runtime.thread_name.as_str())
        .enable_all()
        .build()
        .context("cannot start the async runtime")?;

    let started = {
        let _enter = runtime.enter();
        Engine::start(config.clone())
    };
    let handle = match started {
        Ok(handle) => handle,
        Err(e) => {
            // Dropping the runtime waits for its blocking work without limit; `main` has yet to
            // print the error.
            runtime.shutdown_background();
            return Err(anyhow::Error::new(e).context(format!(
                "could not start host {:?} in {}",
                config.name,
                config.data_dir.display()
            )));
        }
    };
    eprintln!(
        "evy: host {} ({}) started; log at {}",
        config.name,
        handle.snapshot.borrow().host_id,
        config.layout().host_log().display()
    );
    let (signal_tx, mut signal_rx) = mpsc::unbounded_channel::<&'static str>();
    runtime.spawn(forward_signals(signal_tx));

    let name = config.name;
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
                    view.update(cx, evy_desktop::app_view::AppView::begin_shutdown);
                }
            })
            .detach();
            cx.activate(true);
        });

    // Only reached if GPUI returns from its loop instead of exiting the process.
    runtime.shutdown_timeout(desktop.engine_runtime.shutdown_timeout);
    Ok(())
}

/// Sends the name of each SIGINT and SIGTERM until the receiver is gone.
async fn forward_signals(signals: mpsc::UnboundedSender<&'static str>) {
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
        if signals.send(name).is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use super::*;

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        cli: CliCase,
    }

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct CliCase {
        host_id_repeat: String,
        name: String,
        data_dir: String,
        sync_port: String,
        peer_addr: String,
        expected_sync_bind: String,
    }

    static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!("../../../config/fixtures/desktop/main.json")).unwrap()
    });

    #[test]
    fn cli_maps_to_host_config() {
        let case = &FX.cli;
        let id = case.host_id_repeat.repeat(64);
        let cli = Cli::parse_from([
            "evy",
            "--name",
            &case.name,
            "--data-dir",
            &case.data_dir,
            "--runtime",
            "hermes",
            "--sync-port",
            &case.sync_port,
            "--peer-addr",
            &format!("{id}={}", case.peer_addr),
            "--no-relay",
        ]);
        let config = cli.host_config(Settings::defaults());
        assert_eq!(config.name, case.name);
        assert_eq!(config.data_dir, PathBuf::from(&case.data_dir));
        assert_eq!(config.runtime, Some(RuntimeKind::Hermes));
        assert_eq!(
            config.sync_bind,
            Some(case.expected_sync_bind.parse().unwrap())
        );
        assert_eq!(config.peers, vec![id.clone()]);
        assert_eq!(
            config.peer_addrs[&id],
            vec![case.peer_addr.parse::<std::net::SocketAddr>().unwrap()]
        );
        assert!(config.no_relay);

        let plain = Cli::parse_from(["evy"]).host_config(Settings::defaults());
        assert_eq!(plain.sync_bind, None);
        assert!(plain.peers.is_empty());
        assert_eq!(plain.name, Settings::defaults().host().name());
    }
}
