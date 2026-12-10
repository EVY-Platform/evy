//! `evy`: CLI → `HostConfig` → `Engine::start` → window → event pump (owner: Task 11).
//!
//! Current state: the CLI is final and `--print-id` works; the window opens with the real views,
//! fed by a TEMPORARY engine stand-in (`stand_in` below) until Task 11 calls `Engine::start`.
//! Still to do in Task 11: SIGINT/SIGTERM → `AppView::begin_shutdown`.

use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use evy_host::config::{HostConfig, host_id, parse_peer_addr};
use evy_host::runtime::RuntimeKind;
use gpui_kit::TaskExt as _;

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

    // tokio runs on its own worker threads; GPUI owns the main thread.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("evy-tokio")
        .enable_all()
        .build()?;
    // TEMPORARY (Task 11): replace with `Engine::start(config)` inside the runtime.
    let handle = runtime.block_on(async { stand_in::start(&config) })?;

    let name = config.name.clone();
    let fullscreen = cli.fullscreen;
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .with_quit_mode(gpui::QuitMode::LastWindowClosed)
        .run(move |cx| {
            evy_desktop::init(cx);
            evy_desktop::open_main_window(handle, &name, fullscreen, cx).detach_and_log_err(cx);
            cx.activate(true);
        });

    drop(runtime); // shut tokio down after the GPUI loop exits
    Ok(())
}

/// TEMPORARY stand-in for the engine until Task 11 wires `Engine::start` (still a `todo!()`).
/// It opens the real store and publishes a snapshot whose runtime is `Stopped`, so the window can
/// open, list stored chats, accept typing (sending stays disabled) and quit through the real
/// shutdown path. Delete this module when the engine is wired.
mod stand_in {
    use std::sync::Arc;

    use anyhow::Result;
    use evy_host::api::{Command, Event, HostSnapshot, LogLevel, LogLine};
    use evy_host::config::{HostConfig, host_id};
    use evy_host::engine::EngineHandle;
    use evy_host::store::Store;
    use tokio::sync::{mpsc, oneshot, watch};

    pub fn start(config: &HostConfig) -> Result<EngineHandle> {
        let layout = config.layout();
        let id = host_id(&layout.load_or_create_secret_key()?);
        let store = Arc::new(Store::open(&layout.db())?);
        let mut snapshot = HostSnapshot::new(
            id,
            config.name.clone(),
            config.data_dir.clone(),
            config.runtime.unwrap_or_default(),
        );
        snapshot.counts = store.counts()?;
        snapshot.cursors = store.cursors()?;
        let (commands_tx, mut commands_rx) = mpsc::unbounded_channel();
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let (snapshot_tx, snapshot_rx) = watch::channel(snapshot);
        let (done_tx, done_rx) = oneshot::channel();
        tokio::spawn(async move {
            let log = |message: String| {
                let _ = events_tx.send(Event::Log(LogLine::new(
                    LogLevel::Warn,
                    "stand-in",
                    message,
                )));
            };
            log("the engine is not wired yet (Task 11); the runtime stays stopped".into());
            while let Some(command) = commands_rx.recv().await {
                if command == Command::Shutdown {
                    log("shutdown".into());
                    break;
                }
                log(format!("ignored {command:?}"));
            }
            drop(snapshot_tx);
            let _ = done_tx.send(());
        });
        Ok(EngineHandle {
            commands: commands_tx,
            events: events_rx,
            snapshot: snapshot_rx,
            store,
            done: done_rx,
        })
    }
}
