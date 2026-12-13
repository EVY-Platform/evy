//! The history worker: answers the UI's [`HistoryRequest`]s from the engine's store, away from
//! both the engine loop and the UI thread.
//!
//! - **Start:** `start_inner` spawns it before `Core::startup`, so saved chats are served while
//!   sync, adapter cleanup and the runtime are still starting.
//! - **One at a time:** requests are served in arrival order, each read on a blocking thread
//!   (SQLite blocks, and the store's lock may be held by a commit or a sync batch). A request
//!   whose reply receiver is already gone is skipped. A failed read is logged with its details
//!   and answered with a plain message; so is a read that panicked.
//! - **Nothing else kept alive:** it holds the store and the request receiver only, never a
//!   command or event sender.
//! - **Stop:** a sent or dropped stop signal wins over waiting requests. The receiver is dropped,
//!   so queued requests (and any sent later) are answered by a closed reply channel. A read
//!   already running is awaited, never aborted: aborting cannot interrupt SQLite, and the engine
//!   must not release its lock while a read still uses the database. If every history sender is
//!   dropped first, only the worker ends.

use std::sync::{Arc, Mutex};

use anyhow::Result;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::api::{ConversationHistory, ConversationSummary, HistoryRequest, LogSink};
use crate::config::Component;
use crate::store::Store;

/// What the worker reads from. The engine reads its store; tests read from a controlled source.
pub(super) trait HistorySource: Send + Sync + 'static {
    fn list(&self) -> Result<Vec<ConversationSummary>>;
    fn open(&self, conversation_id: &str) -> Result<ConversationHistory>;
}

impl HistorySource for Store {
    fn list(&self) -> Result<Vec<ConversationSummary>> {
        Ok(self.conversations()?.into_iter().map(Into::into).collect())
    }

    fn open(&self, conversation_id: &str) -> Result<ConversationHistory> {
        let (conversation, turns) = self.conversation_history(conversation_id)?;
        Ok(ConversationHistory {
            conversation_id: conversation_id.to_owned(),
            title: conversation.map(|c| c.title),
            turns: turns.into_iter().map(Into::into).collect(),
        })
    }
}

/// [`super::EngineHooks::history_gate`]: each read first waits for one message on the gate (or
/// for its sender to be dropped).
pub type HistoryGate = Arc<Mutex<std::sync::mpsc::Receiver<()>>>;

/// The store behind a test gate.
pub(super) struct Gated {
    pub source: Arc<dyn HistorySource>,
    pub gate: HistoryGate,
}

impl Gated {
    fn wait(&self) {
        let gate = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        let _ = gate.recv();
    }
}

impl HistorySource for Gated {
    fn list(&self) -> Result<Vec<ConversationSummary>> {
        self.wait();
        self.source.list()
    }

    fn open(&self, conversation_id: &str) -> Result<ConversationHistory> {
        self.wait();
        self.source.open(conversation_id)
    }
}

/// The running worker, owned by the engine loop.
pub(super) struct HistoryWorker {
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
    log: LogSink,
}

impl HistoryWorker {
    /// Spawn the worker on the current tokio runtime.
    pub fn start(
        source: Arc<dyn HistorySource>,
        requests: mpsc::UnboundedReceiver<HistoryRequest>,
        log: LogSink,
    ) -> Self {
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(run(source, requests, stopped, log.clone()));
        HistoryWorker {
            stop: Some(stop),
            task: Some(task),
            log,
        }
    }

    /// Stop taking requests. Queued ones are dropped; a read already running finishes.
    pub fn signal_stop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }

    /// [`Self::signal_stop`], then wait for the worker (and any read it is running) to end.
    pub async fn join(&mut self) {
        self.signal_stop();
        if let Some(task) = self.task.take()
            && let Err(e) = task.await
        {
            self.log.error(
                Component::Engine,
                format!("the history worker ended badly: {e}"),
            );
        }
    }
}

async fn run(
    source: Arc<dyn HistorySource>,
    mut requests: mpsc::UnboundedReceiver<HistoryRequest>,
    mut stop: oneshot::Receiver<()>,
    log: LogSink,
) {
    loop {
        let request = tokio::select! {
            biased;
            _ = &mut stop => return,
            request = requests.recv() => match request {
                Some(request) => request,
                // Every history sender is gone: nothing more to answer.
                None => return,
            },
        };
        serve(&source, request, &log).await;
    }
}

async fn serve(source: &Arc<dyn HistorySource>, request: HistoryRequest, log: &LogSink) {
    match request {
        HistoryRequest::List { reply } => {
            if reply.is_closed() {
                return;
            }
            let source = source.clone();
            let result = read(log, "the chat list", move || source.list()).await;
            let _ = reply.send(result.map_err(|()| "EVY couldn't load the chat list.".to_owned()));
        }
        HistoryRequest::Open {
            conversation_id,
            reply,
        } => {
            if reply.is_closed() {
                return;
            }
            let source = source.clone();
            let what = format!("chat {conversation_id}");
            let result = read(log, &what, move || source.open(&conversation_id)).await;
            let _ = reply.send(result.map_err(|()| "EVY couldn't load this chat.".to_owned()));
        }
    }
}

/// Run `f` on a blocking thread. Failures are logged here with their details.
async fn read<T: Send + 'static>(
    log: &LogSink,
    what: &str,
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T, ()> {
    match tokio::task::spawn_blocking(f).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(e)) => {
            log.warn(Component::Engine, format!("reading {what}: {e:#}"));
            Err(())
        }
        Err(e) => {
            log.error(Component::Engine, format!("reading {what} failed: {e}"));
            Err(())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc as std_mpsc;

    use anyhow::anyhow;

    use super::*;
    use crate::timing::TIMING;

    /// A source whose reads each wait for a release and then return what the test queued.
    struct Controlled {
        releases: Mutex<std_mpsc::Receiver<Result<Vec<ConversationSummary>, String>>>,
        started: mpsc::UnboundedSender<()>,
    }

    impl HistorySource for Controlled {
        fn list(&self) -> Result<Vec<ConversationSummary>> {
            let _ = self.started.send(());
            let next = self.releases.lock().unwrap().recv();
            match next {
                Ok(Ok(rows)) => Ok(rows),
                Ok(Err(e)) => Err(anyhow!(e)),
                Err(_) => Err(anyhow!("released without an answer")),
            }
        }

        fn open(&self, conversation_id: &str) -> Result<ConversationHistory> {
            let turns = self.list()?;
            Ok(ConversationHistory {
                conversation_id: conversation_id.to_owned(),
                title: turns.first().map(|t| t.title.clone()),
                turns: Vec::new(),
            })
        }
    }

    struct Rig {
        requests: mpsc::UnboundedSender<HistoryRequest>,
        release: std_mpsc::Sender<Result<Vec<ConversationSummary>, String>>,
        started: mpsc::UnboundedReceiver<()>,
        worker: HistoryWorker,
        logs: mpsc::UnboundedReceiver<crate::api::LogLine>,
    }

    fn rig() -> Rig {
        let (release, releases) = std_mpsc::channel();
        let (started_tx, started) = mpsc::unbounded_channel();
        let source = Arc::new(Controlled {
            releases: Mutex::new(releases),
            started: started_tx,
        });
        let (requests, requests_rx) = mpsc::unbounded_channel();
        let (log, logs) = LogSink::channel();
        Rig {
            requests,
            release,
            started,
            worker: HistoryWorker::start(source, requests_rx, log),
            logs,
        }
    }

    fn row(title: &str) -> ConversationSummary {
        ConversationSummary {
            id: title.to_owned(),
            title: title.to_owned(),
            updated_at_ms: 0,
            turn_count: 0,
        }
    }

    impl Rig {
        fn list(&self) -> oneshot::Receiver<Result<Vec<ConversationSummary>, String>> {
            let (reply, rx) = oneshot::channel();
            self.requests.send(HistoryRequest::List { reply }).unwrap();
            rx
        }

        /// Wait until the worker has started a read.
        async fn read_started(&mut self) {
            within("a read to start", self.started.recv())
                .await
                .expect("the source is alive");
        }
    }

    async fn within<T>(what: &str, f: impl std::future::Future<Output = T>) -> T {
        tokio::time::timeout(TIMING.timeout(), f)
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
    }

    #[tokio::test]
    async fn a_delayed_read_answers_in_order_and_a_failure_does_not_stop_the_worker() {
        let mut rig = rig();
        let first = rig.list();
        let second = rig.list();
        rig.read_started().await;
        rig.release.send(Ok(vec![row("first")])).unwrap();
        let answer = within("the first reply", first).await.unwrap();
        assert_eq!(answer.unwrap(), vec![row("first")]);
        rig.read_started().await;
        rig.release.send(Err("disk I/O error".into())).unwrap();
        let failed = within("the failed reply", second).await.unwrap();
        // The view gets a plain message; the details stay in the host log.
        let message = failed.unwrap_err();
        assert!(!message.contains("disk I/O error"), "{message}");
        let logged = within("the log line", rig.logs.recv()).await.unwrap();
        assert!(logged.message.contains("disk I/O error"), "{logged:?}");
        let third = {
            let (reply, rx) = oneshot::channel();
            rig.requests.send(HistoryRequest::List { reply }).unwrap();
            rx
        };
        rig.read_started().await;
        rig.release.send(Ok(vec![row("third")])).unwrap();
        assert_eq!(
            within("the third reply", third).await.unwrap().unwrap(),
            vec![row("third")]
        );
    }

    #[tokio::test]
    async fn an_abandoned_request_is_skipped() {
        let mut rig = rig();
        let held = rig.list();
        rig.read_started().await;
        // Dropped before the worker gets to it: it is never read.
        drop(rig.list());
        let wanted = rig.list();
        rig.release.send(Ok(vec![row("held")])).unwrap();
        within("the held reply", held).await.unwrap().unwrap();
        rig.read_started().await;
        rig.release.send(Ok(vec![row("wanted")])).unwrap();
        assert_eq!(
            within("the wanted reply", wanted).await.unwrap().unwrap(),
            vec![row("wanted")]
        );
        assert!(
            rig.started.try_recv().is_err(),
            "the dropped request was not read"
        );
    }

    #[tokio::test]
    async fn stop_finishes_the_running_read_and_closes_the_queue() {
        let mut rig = rig();
        let running = rig.list();
        rig.read_started().await;
        let queued = rig.list();
        rig.worker.signal_stop();
        rig.release.send(Ok(vec![row("running")])).unwrap();
        within("the worker", rig.worker.join()).await;
        // The running read finished and answered; the queued one was refused, unread.
        assert!(within("the running reply", running).await.is_ok());
        assert!(within("the queued reply", queued).await.is_err());
        assert!(rig.started.try_recv().is_err());
        // Later requests cannot be queued at all.
        let (reply, _rx) = oneshot::channel();
        assert!(rig.requests.send(HistoryRequest::List { reply }).is_err());
    }

    #[tokio::test]
    async fn dropping_every_sender_ends_only_the_worker() {
        let mut rig = rig();
        drop(rig.requests);
        within("the worker", rig.worker.join()).await;
    }
}
