//! Scriptable ACP v1 agent on stdio for tests (owner: Task 2).
//!
//! - `--state-dir <dir>`: sessions persist as `<dir>/<session_id>.json` in the format documented in
//!   `evy_host::runtime::fake` (`{"messages":[{"role":"user"|"assistant","text":"…"}]}`), so
//!   `session/load` works across restarts and replays history as chunks. A file dropped into the
//!   dir by the fake adapter is loadable (that is how it imports).
//! - `--name <agentInfo name>`, `--chunk-delay-ms <ms>`.
//!
//! Prompt keywords: `recall <key>` answers from history ("my code is X" → "X"); `slow` streams
//! until cancelled; `crash` exits mid-turn; anything else echoes.
//!
//! Capabilities to advertise: `loadSession: true`, `sessionCapabilities: {list, close}`.

use std::path::PathBuf;

use clap::Parser;

#[derive(Debug, Parser)]
#[command(
    name = "evy-fake-agent",
    about = "Scriptable ACP v1 agent for EVY tests"
)]
struct Args {
    /// Directory holding `<session_id>.json` session files.
    #[arg(long, env = "EVY_FAKE_STATE_DIR")]
    state_dir: PathBuf,
    /// `agentInfo.name` reported in `initialize`.
    #[arg(long, env = "EVY_FAKE_NAME", default_value = "evy-fake-agent")]
    name: String,
    /// Delay between streamed chunks.
    #[arg(long, env = "EVY_FAKE_CHUNK_DELAY_MS", default_value_t = 5)]
    chunk_delay_ms: u64,
}

fn main() {
    let args = Args::parse();
    eprintln!("evy-fake-agent: not implemented yet (Task 2): {args:?}"); // stub: remove when implemented
    std::process::exit(2);
}
