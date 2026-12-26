//! How the engine ends: gracefully after `Command::Shutdown`, because a required part failed, or at
//! once as if the process died. In each case it has stopped all of its own work by then.

use std::fmt::Display;

use super::grants::StoreUnavailable;
use super::supervise::Runtime;
use super::{Core, Exit};
use crate::api::{Event, PromptRefusal, StartFailure, StoreName};
use crate::config::Component;
use crate::store::database_failed;

impl Core {
    /// Graceful, once the active turn has finished or was given up on after `shutdown_turn_wait`:
    /// shut down the ACP connection, `stop()` both adapters, close sync, stop the history worker,
    /// release the lock. Ollama keeps running. Returns the failure of a required part meanwhile.
    pub(super) async fn shutdown(&mut self) -> Option<StartFailure> {
        if let Some(turn) = self.retire_turn() {
            self.emit(Event::TurnFailed {
                conversation_id: turn.conversation_id,
                error: "EVY closed before finishing this reply.".to_owned(),
                said: false,
                cancelled: true,
                returned: None,
            });
        }
        self.close().await;
        let failure = self.failed_since_the_loop()?;
        self.log
            .error(Component::Engine, format!("stopped: {failure}"));
        self.drain_logs();
        Some(failure)
    }

    /// The first failure of a required part that came after the loop ended.
    fn failed_since_the_loop(&mut self) -> Option<StartFailure> {
        match self.stop.take() {
            Some(Exit::Failed(failure)) => Some(failure),
            _ => self.failures.try_recv().ok(),
        }
    }

    /// Ends the loop with `exit`, unless something ended it before.
    pub(super) fn end(&self, exit: Exit) {
        self.stop.get_or_init(|| exit);
    }

    /// The store `name` returned `error` for something it had to do. EVY stops, and the start screen
    /// takes over.
    pub(super) fn store_failed(&self, name: StoreName, error: &anyhow::Error) {
        let layout = self.config.layout();
        let path = match name {
            StoreName::Chat => layout.db(),
            StoreName::Permissions => layout.permissions_db(),
        };
        self.end(Exit::Failed(StartFailure::at(name.part(), &path, error)));
    }

    /// The chat store returned `error`. When its database failed, EVY stops. Any other error is about
    /// what it was asked to do, and the store works: it is logged for `component`.
    pub(super) fn chat_store_said(&self, component: Component, error: &anyhow::Error) {
        if database_failed(error) {
            self.store_failed(StoreName::Chat, error);
        } else {
            self.log.error(component, format!("{error:#}"));
        }
    }

    /// [`Self::store_failed`] for the permission store, which failed while `doing` something.
    pub(super) fn permissions_failed(
        &self,
        doing: impl Display + Send + Sync + 'static,
        error: StoreUnavailable,
    ) {
        let error = anyhow::Error::new(error).context(doing);
        self.store_failed(StoreName::Permissions, &error);
    }

    /// Stops because of `failure`. Nothing more is saved: the turn and the line stay as the stores
    /// have them, and the next start goes on from there. A message no store has goes back to me.
    pub(super) async fn fail(&mut self, failure: StartFailure) -> Option<StartFailure> {
        self.log
            .error(Component::Engine, format!("stopping: {failure}"));
        if let Some(turn) = self.turn.take()
            && !turn.from_line
            && let Some(message_id) = turn.message_id
        {
            self.emit(Event::PromptRefused {
                message_id,
                conversation_id: turn.conversation_id,
                text: turn.user_text,
                reason: PromptRefusal::NotSaved,
            });
        }
        self.close().await;
        Some(failure)
    }

    /// Stops everything the engine runs.
    async fn close(&mut self) {
        // Abort in-flight work (a launch task drops its connection, which kills the child).
        self.tasks.shutdown().await;
        self.switch = None;
        if let Some(conn) = self.take_conn() {
            conn.shutdown(self.config.settings.engine().stop_grace)
                .await;
        }
        // Both, not only the current one: a switch in flight, or a rollback whose stop failed, can
        // leave the other runtime running. Stopping one that never ran is quick and quiet.
        for kind in [self.kind, self.kind.other()] {
            if let Err(e) = self.adapter(kind).stop().await {
                self.log
                    .warn(Component::Engine, format!("stopping {kind}: {e:#}"));
            }
        }
        self.model.shutdown().await;
        if let Some(sync) = self.sync.take() {
            sync.shutdown().await;
        }
        self.runtime = Runtime::Stopped;
        self.history.join().await;
        self.log.info(Component::Engine, "stopped");
        self.drain_logs();
        self.publish();
    }

    /// Drops everything at once, as if the process died: children are killed, nothing more is
    /// committed. A history read already running is still awaited: the lock must outlive it.
    pub(super) async fn abort(&mut self, why: &str) -> Option<StartFailure> {
        self.log
            .warn(Component::Engine, format!("stopping abruptly: {why}"));
        self.turn = None;
        self.runtime = Runtime::Stopped;
        self.switch = None;
        self.tasks.shutdown().await;
        self.model.shutdown().await;
        if let Some(sync) = self.sync.take() {
            sync.shutdown().await;
        }
        self.history.join().await;
        self.drain_logs();
        self.publish();
        None
    }

    fn drain_logs(&mut self) {
        while let Ok(line) = self.log_rx.try_recv() {
            self.on_log(line);
        }
    }
}
