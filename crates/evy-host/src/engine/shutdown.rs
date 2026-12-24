//! How the engine ends: gracefully after `Command::Shutdown`, or at once as if the process died.

use super::Core;
use super::supervise::Runtime;
use crate::api::Event;
use crate::config::Component;

impl Core {
    /// Graceful, once the active turn has finished or was given up on after `shutdown_turn_wait`:
    /// shut down the ACP connection, `stop()` both adapters, close sync, stop the history worker,
    /// release the lock. Ollama keeps running.
    pub(super) async fn shutdown(&mut self) {
        if let Some(turn) = self.retire_turn()
            && turn.untold.is_none()
        {
            self.emit(Event::TurnFailed {
                conversation_id: turn.conversation_id,
                error: "EVY closed before finishing this reply.".to_owned(),
                cancelled: true,
            });
        }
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
        self.lock.take();
        self.log.info(Component::Engine, "stopped");
        self.drain_logs();
        self.publish();
    }

    /// Drops everything at once, as if the process died: children are killed, nothing more is
    /// committed. A history read already running is still awaited: the lock must outlive it.
    pub(super) async fn abort(&mut self, why: &str) {
        self.log
            .warn(Component::Engine, format!("stopping abruptly: {why}"));
        self.tasks.abort_all();
        self.turn = None;
        self.runtime = Runtime::Stopped;
        self.switch = None;
        self.sync.take();
        self.history.join().await;
        self.lock.take();
        self.drain_logs();
        self.publish();
    }

    fn drain_logs(&mut self) {
        while let Ok(line) = self.log_rx.try_recv() {
            self.on_log(line);
        }
    }
}
