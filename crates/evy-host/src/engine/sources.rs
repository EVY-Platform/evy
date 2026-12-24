//! What the engine loop's `select!` waits on. A source that is not there never resolves, so its
//! branch stays quiet until there is one.

use std::sync::Arc;

use tokio::sync::{oneshot, watch};

use crate::acp::{AcpConnection, PromptStream, TurnEvent};
use crate::tools::permissions::CheckReply;

pub(super) async fn recv_turn(stream: Option<&mut PromptStream>) -> Option<TurnEvent> {
    match stream {
        Some(stream) => stream.recv().await,
        None => std::future::pending().await,
    }
}

pub(super) async fn check_left(waiting: Vec<&mut oneshot::Sender<CheckReply>>) {
    if waiting.is_empty() {
        return std::future::pending().await;
    }
    futures::future::select_all(waiting.into_iter().map(|reply| Box::pin(reply.closed()))).await;
}

pub(super) async fn conn_closed(conn: Option<Arc<AcpConnection>>) -> (u64, String) {
    match conn {
        Some(conn) => (conn.id(), conn.closed().await),
        None => std::future::pending().await,
    }
}

pub(super) async fn watch_changed<T>(rx: Option<&mut watch::Receiver<T>>) -> bool {
    match rx {
        Some(rx) => rx.changed().await.is_ok(),
        None => std::future::pending().await,
    }
}
