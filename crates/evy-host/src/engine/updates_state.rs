//! An agent that is tried beside the one in use: it starts, opens one session and ends again.
//! [`super::updates`] has it done.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, ensure};
use evy_contracts::runtime_names::RuntimeKind;
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::checks::{Checked, PartChecks};
use super::clock::Clock;
use super::fixes_state::Stopper;
use crate::config::Component;
use crate::deps::provider::Resolved;
use crate::log::LogSink;
use crate::runtime::endpoints::LaunchEndpoints;
use crate::runtime::{RuntimeAdapter, StartedRuntime};

/// The launch of an agent that is tried beside the one in use.
pub(super) struct Trial {
    pub(super) kind: RuntimeKind,
    pub(super) launch: u64,
    /// The job it is, whose preparation says this last, and ends by `stopper`. `heard_at`: when it last
    /// said something or began. `None`: nothing waits for its next word.
    pub(super) op: u64,
    pub(super) doing: Option<String>,
    pub(super) heard_at: Option<Instant>,
    pub(super) stopper: Stopper,
    /// The sessions its hook attached from.
    pub(super) attached: mpsc::UnboundedSender<String>,
}

/// What an agent is tried with.
pub(super) struct Trying {
    pub(super) adapter: Arc<dyn RuntimeAdapter>,
    pub(super) checks: Arc<dyn PartChecks>,
    pub(super) endpoints: LaunchEndpoints,
    pub(super) attached: mpsc::UnboundedReceiver<String>,
    pub(super) log: LogSink,
    pub(super) clock: Clock,
    /// For its session, once it started.
    pub(super) limit: Duration,
    pub(super) grace: Duration,
}

impl Trying {
    /// Starts the agent, sees its hook attach from one session and ends it. Returns what it ran from.
    pub(super) async fn run(mut self) -> Result<Vec<Resolved>> {
        self.adapter.check_settings()?;
        let started = self.adapter.start(self.log.clone(), self.endpoints.clone());
        let proved = match started.await {
            Ok(started) => {
                let ran = self.adapter.programs();
                let mut clock = self.clock.clone();
                let late = clock.now() + self.limit;
                let proved = tokio::select! {
                    proved = self.prove(&started, &ran) => proved,
                    () = clock.wait(Some(late)) => Err(anyhow!("its hook did not attach in time")),
                };
                started.conn.shutdown(self.grace).await;
                proved.map(|()| ran)
            }
            Err(error) => Err(error),
        };
        let left = self.adapter.stop().await?;
        ensure!(
            left.0.is_empty(),
            "it left the processes {:?} running",
            left.0
        );
        proved
    }

    async fn prove(&mut self, started: &StartedRuntime, ran: &[Resolved]) -> Result<()> {
        let programs = ran.iter().map(|program| program.program.clone()).collect();
        (self.checks.check(&Checked::Agent { programs }).await)
            .map_err(|fault| anyhow::Error::msg(fault.reason()))?;
        let cwd = self.adapter.describe().session_cwd;
        let session = started.conn.new_session(&cwd).await?;
        let line = format!("the try of {} waits for its hook", self.adapter.kind());
        self.log.info(Component::Engine, line);
        while self.attached.recv().await.context("EVY is closing")? != session {}
        self.adapter.discard_session(&started.conn, &session).await;
        Ok(())
    }
}
