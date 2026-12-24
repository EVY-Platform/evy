//! The agent's process: its lines in, its lines out, its stderr and its exit. Each function here is
//! one task of a connection; what the lines mean is the dispatcher's.

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::channel;
use crate::config::Component;
use crate::log::LogSink;

pub(super) enum Outgoing {
    Line(String),
    CloseStdin,
}

/// Queues `line` for the agent. `false` once the writer ended, because `shutdown` closed stdin or
/// because a write failed. Callers may ignore that: in both cases the connection is closing, and
/// the dispatcher then fails whatever is pending (`Dispatcher::finish`).
pub(super) fn queue(out: &mpsc::UnboundedSender<Outgoing>, line: String) -> bool {
    out.send(Outgoing::Line(line)).is_ok()
}

/// Owns the child's stdin. A failed write ends it and is reported through `failed`, which is
/// dropped unused when stdin is closed on purpose.
pub(super) async fn write_loop(
    mut stdin: ChildStdin,
    mut rx: mpsc::UnboundedReceiver<Outgoing>,
    failed: oneshot::Sender<String>,
    log: LogSink,
) {
    while let Some(message) = rx.recv().await {
        match message {
            Outgoing::Line(mut line) => {
                line.push('\n');
                let written = async {
                    stdin.write_all(line.as_bytes()).await?;
                    stdin.flush().await
                }
                .await;
                if let Err(e) = written {
                    let reason = format!("writing to the agent failed: {e}");
                    log.warn(Component::Acp, reason.clone());
                    channel::answer(failed, reason);
                    return;
                }
            }
            Outgoing::CloseStdin => return,
        }
    }
}

/// Owns the child's stdout and forwards its raw lines; the dispatcher parses them.
pub(super) async fn read_lines(
    stdout: ChildStdout,
    tx: mpsc::UnboundedSender<String>,
    log: LogSink,
) {
    let mut reader = BufReader::new(stdout);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf).await {
            Ok(0) => return,
            Ok(_) => {
                if tx.send(String::from_utf8_lossy(&buf).into_owned()).is_err() {
                    return;
                }
            }
            Err(e) => {
                log.warn(
                    Component::Acp,
                    format!("reading from the agent failed: {e}"),
                );
                return;
            }
        }
    }
}

/// Forwards the child's stderr to the log line by line, never parsed.
pub(super) async fn forward_stderr(stderr: ChildStderr, log: LogSink) {
    let mut lines = BufReader::new(stderr).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if !line.trim().is_empty() {
            log.info(Component::Agent, line);
        }
    }
}

/// Owns the child: reports its exit, or kills it once `kill` is cancelled.
pub(super) async fn wait_child(
    mut child: Child,
    kill: CancellationToken,
    exit: oneshot::Sender<String>,
) {
    let status = tokio::select! {
        status = child.wait() => status,
        () = kill.cancelled() => {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "SIGKILL to a child not yet reaped cannot fail; the wait says how it ended"
            )]
            let _ = child.start_kill();
            child.wait().await
        }
    };
    let reason = match status {
        Ok(status) => describe_exit(status),
        Err(e) => format!("waiting for the agent failed: {e}"),
    };
    channel::answer(exit, reason);
}

fn describe_exit(status: std::process::ExitStatus) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return format!("agent exited on signal {signal}");
        }
    }
    match status.code() {
        Some(code) => format!("agent exited with code {code}"),
        None => format!("agent exited ({status})"),
    }
}
