//! `evy`: CLI → `HostConfig` → `Engine::start` → window → event pump.
//!
//! - The engine runs on a tokio runtime that lives for the whole process; GPUI owns the main
//!   thread. The window talks to the engine only through the `EngineHandle`.
//! - Quitting: Cmd-Q, closing the last window, SIGINT and SIGTERM all go through
//!   `AppView::begin_shutdown`: `Command::Shutdown`, "Closing…", wait for the engine's `done`
//!   (capped), then quit. The `commands` sender stays alive until then (dropping every sender
//!   counts as host death).
//! - Configuration: CLI flags win over the allowlisted environment (`config/env.json`), which
//!   wins over the packaged defaults. The environment is read once, here. Desktop settings
//!   (`config/desktop.json`: window, theme, formats, this runtime's threads) come from
//!   `evy_desktop::settings`.
//! - If the configuration is invalid, or the engine cannot start (for example the data dir is
//!   locked by another instance), print why and exit non-zero instead of opening a window.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::Parser;
use evy_host::config::{Environment, HostConfig, Settings, host_id, parse_peer_addr};
use evy_host::engine::Engine;
use evy_host::runtime::RuntimeKind;
use tokio::sync::mpsc;

#[derive(Debug, Parser)]
#[command(name = "evy", version, about = "EVY desktop host")]
struct Cli {
    /// Data directory (default: EVY_DATA_DIR, else ~/Library/Application Support/EVY/default).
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
    /// Flags over `settings` (already the environment over the packaged defaults).
    fn host_config(&self, settings: Settings) -> HostConfig {
        let name = self
            .name
            .clone()
            .unwrap_or_else(|| settings.host().name().to_owned());
        let data_dir = self
            .data_dir
            .clone()
            .unwrap_or_else(|| settings.default_data_dir().to_path_buf());
        let sync_bind = self.sync_port.map(|port| settings.fixed_sync_bind(port));
        let mut config = HostConfig::new(name, data_dir).with_settings(settings);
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
        config.sync_bind = sync_bind;
        config
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let settings = match Settings::resolve(&Environment::from_process()) {
        Ok(settings) => settings,
        Err(e) => {
            eprintln!("evy: invalid configuration: {e:#}");
            return ExitCode::FAILURE;
        }
    };
    let config = cli.host_config(settings);
    let desktop = evy_desktop::settings::desktop();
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
        .worker_threads(desktop.engine_runtime.worker_threads)
        .thread_name(desktop.engine_runtime.thread_name.as_str())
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
    runtime.shutdown_timeout(desktop.engine_runtime.shutdown_timeout);
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use super::*;

    /// Test data (`config/fixtures/desktop/main.json`).
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        cli: CliCase,
        data_dir: DataDirCase,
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

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct DataDirCase {
        from_env: String,
        from_flag: String,
        home: String,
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

    /// `--data-dir` wins over `EVY_DATA_DIR`, which wins over the packaged default.
    #[test]
    fn data_dir_precedence() {
        let case = &FX.data_dir;
        let env = Environment::from_pairs([
            ("EVY_DATA_DIR", case.from_env.as_str()),
            ("HOME", case.home.as_str()),
        ]);
        let settings = Settings::resolve(&env).unwrap();
        let from_env = Cli::parse_from(["evy"]).host_config(settings.clone());
        assert_eq!(from_env.data_dir, PathBuf::from(&case.from_env));
        let from_flag =
            Cli::parse_from(["evy", "--data-dir", &case.from_flag]).host_config(settings);
        assert_eq!(from_flag.data_dir, PathBuf::from(&case.from_flag));
        let home_only =
            Settings::resolve(&Environment::from_pairs([("HOME", case.home.as_str())])).unwrap();
        let config = Cli::parse_from(["evy"]).host_config(home_only);
        assert!(config.data_dir.starts_with(&case.home));
        assert_ne!(config.data_dir, PathBuf::from(&case.home));
    }
}
