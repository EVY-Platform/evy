//! `RuntimeAdapter::steer` in both forms, against `evy-fake-agent` standing in for Pi (the
//! `_session/steering` method) and for Hermes (a second prompt, answered with a line of text).

#![expect(clippy::unwrap_used, reason = "test code")]

use evy_contracts::runtime_names::RuntimeKind;
use evy_host::acp::{AcpConnection, PromptStream, Steered, TurnEvent, TurnOutcome};
use evy_host::log::{LogLine, LogSink};
use evy_host::runtime::RuntimeAdapter as _;
use evy_host::runtime::endpoints::HookEndpoint;
use evy_host::runtime::fake::{FAKE, FakeAdapter, FakeSteering};
use evy_test_support::timing::TIMING;
use tokio::sync::mpsc;
use tokio::time::timeout;

#[path = "support/prompt_stream.rs"]
mod prompt_stream;
use prompt_stream::{collect, message_text};

const TASK: &str = "paint the fence red";
const CORRECTION: &str = "use the blue one instead";

struct Rig {
    adapter: FakeAdapter,
    conn: AcpConnection,
    session: String,
    logs: mpsc::UnboundedReceiver<LogLine>,
    _dir: tempfile::TempDir,
}

impl Rig {
    async fn start(kind: RuntimeKind, steering: FakeSteering) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let agent = env!("CARGO_BIN_EXE_evy-fake-agent");
        let adapter = FakeAdapter::new(kind, dir.path(), agent);
        adapter.skip_attach();
        adapter.set_steering(steering);
        let (log, logs) = LogSink::channel();
        let started = adapter.start(log, HookEndpoint::new("", "")).await.unwrap();
        let cwd = dir.path().to_str().unwrap();
        let session = started.conn.new_session(cwd).await.unwrap();
        Rig {
            adapter,
            conn: started.conn,
            session,
            logs,
            _dir: dir,
        }
    }

    /// Starts [`TASK`], which runs until [`FakeAdapter::release_turns`].
    async fn running(&self) -> Task {
        self.adapter.hold_turns().unwrap();
        let mut stream = self.conn.prompt(&self.session, TASK);
        let first = timeout(TIMING.timeout(), stream.recv()).await.unwrap();
        assert!(matches!(first, Some(TurnEvent::ThoughtChunk(_))));
        Task {
            stream,
            events: Vec::new(),
        }
    }

    /// Whether the agent was given `text` for the running task.
    fn send(&self, text: &str) -> bool {
        self.adapter.steer(&self.conn, &self.session, text)
    }

    async fn steer(&self, task: &mut Task, text: &str) -> Steered {
        assert!(self.send(text), "no task runs");
        task.steered().await
    }

    /// Ends the task: its reply is whole and holds nothing of the steering.
    async fn finishes_undisturbed(&self, task: Task) {
        self.adapter.release_turns().unwrap();
        assert_eq!(task.reply().await, FAKE.replies.echo(TASK));
    }

    /// The log says why, and nothing in it is the owner's.
    fn assert_logged(&mut self, reason: &str) {
        let lines: Vec<String> = std::iter::from_fn(|| self.logs.try_recv().ok())
            .map(|line| line.message)
            .collect();
        let refused = format!("refused: {reason}");
        assert!(
            lines.iter().any(|line| line.ends_with(&refused)),
            "{lines:?}"
        );
        assert!(
            !lines.iter().any(|line| line.contains(CORRECTION)),
            "{lines:?}"
        );
    }
}

/// A running task, and what its stream has said since it was steered.
struct Task {
    stream: PromptStream,
    events: Vec<TurnEvent>,
}

impl Task {
    /// Reads on until the stream says what became of a message.
    async fn steered(&mut self) -> Steered {
        loop {
            let event = timeout(TIMING.timeout(), self.stream.recv()).await;
            match event.expect("the steer was not answered").unwrap() {
                TurnEvent::Steered(steered) => return steered,
                event => self.events.push(event),
            }
        }
    }

    async fn reply(self) -> String {
        message_text(&self.events) + &reply(self.stream).await
    }
}

async fn reply(stream: PromptStream) -> String {
    let (events, outcome) = collect(stream).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    message_text(&events)
}

#[tokio::test]
async fn a_running_turn_takes_each_message_in_order() {
    for kind in RuntimeKind::ALL {
        let rig = Rig::start(kind, FakeSteering::Takes).await;
        let mut task = rig.running().await;
        for text in [CORRECTION, "two coats\nand {text}"] {
            let steered = rig.steer(&mut task, text).await;
            assert_eq!(steered, Steered::Taken, "{kind}");
        }
        let taken = [CORRECTION, "two coats\nand {text}"];
        assert_eq!(rig.adapter.steered().unwrap(), taken, "{kind}");
        rig.finishes_undisturbed(task).await;
        assert_eq!(rig.adapter.prompted().len(), 1, "{kind}: still one prompt");
    }
}

#[tokio::test]
async fn an_idle_session_is_not_steered_and_starts_nothing() {
    for kind in RuntimeKind::ALL {
        let rig = Rig::start(kind, FakeSteering::Takes).await;
        let task = rig.running().await;
        rig.finishes_undisturbed(task).await;
        assert!(!rig.send(CORRECTION), "{kind}");
        // Answered after anything the steer could have started.
        rig.conn.list_sessions().await.unwrap();
        assert_eq!(rig.adapter.prompted().len(), 1, "{kind}");
        assert_eq!(rig.adapter.steered().unwrap(), [""; 0], "{kind}");
    }
}

#[tokio::test]
async fn a_message_the_agent_does_not_take_is_refused_and_the_turn_goes_on() {
    let (pi, hermes) = (RuntimeKind::Pi, RuntimeKind::Hermes);
    for (kind, steering, reason) in [
        (pi, FakeSteering::Refuses, "failed"),
        (pi, FakeSteering::Unrecognised, "unknown_outcome"),
        (pi, FakeSteering::Unadvertised, "not_advertised"),
        (hermes, FakeSteering::Refuses, "not_confirmed"),
    ] {
        let mut rig = Rig::start(kind, steering).await;
        let mut task = rig.running().await;
        let steered = rig.steer(&mut task, CORRECTION).await;
        assert_eq!(steered, Steered::Refused, "{steering:?}");
        rig.assert_logged(reason);
        rig.finishes_undisturbed(task).await;
        assert_eq!(rig.adapter.prompted().len(), 1, "{steering:?}");
    }
}

/// ACP does not say which request a message answers, so a line the client does not know stays in
/// the reply.
#[tokio::test]
async fn an_unknown_answer_to_the_command_is_no_confirmation() {
    let mut rig = Rig::start(RuntimeKind::Hermes, FakeSteering::Unrecognised).await;
    let mut task = rig.running().await;
    let steered = rig.steer(&mut task, CORRECTION).await;
    assert_eq!(steered, Steered::Refused);
    rig.assert_logged("not_confirmed");
    rig.adapter.release_turns().unwrap();
    assert!(task.reply().await.contains(&FAKE.steering.unrecognised));
}

/// Hermes kept the message: its reply comes on a stream of its own, and it runs once.
#[tokio::test]
async fn a_message_the_agent_queued_runs_once_on_its_own_stream() {
    let rig = Rig::start(RuntimeKind::Hermes, FakeSteering::Queues).await;
    let mut task = rig.running().await;
    assert!(rig.send(CORRECTION));
    rig.adapter.release_turns().unwrap();
    let steered = task.steered().await;
    assert_eq!(task.reply().await, FAKE.replies.echo(TASK));
    let Steered::Held(held) = steered else {
        panic!("not held: {steered:?}");
    };
    assert_eq!(reply(held).await, FAKE.replies.echo(CORRECTION));
    assert_eq!(rig.adapter.prompted().len(), 2);
    let next = rig.conn.prompt(&rig.session, TASK);
    assert_eq!(reply(next).await, FAKE.replies.echo(TASK));
}
