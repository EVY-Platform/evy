//! The one message about all that EVY installs on a computer it is new to.

use evy_contracts::installs::Source;
use evy_contracts::messages::FIRST_START;
use evy_host::api::ClassifierStatus;
use evy_host::deps::fake::FakeTool;

use tokio::sync::Notify;

use super::classifier::Library;
use super::ends::with_tools;
use super::*;

const TOOLS: [&str; 5] = ["ollama", "node", "pi", "pi-acp", "chrome-devtools-mcp"];
const EVERYTHING: &str = "EVY is installing Ollama to run the local model, its own copy of the model, the step \
     checker’s library to check each step, and Node.js, browser support, Pi and Pi's ACP adapter to handle my \
     requests. I can type now. My messages wait until EVY is ready.";
const LIBRARY_ONLY: &str = "EVY is installing the step checker’s library to check each step. I can type now. My \
     messages wait until EVY is ready.";

/// A computer that EVY is new to, where EVY can install the server and the model.
struct NewComputer {
    bench: Bench,
    library: Library,
    tools: Vec<Arc<FakeTool>>,
}

impl NewComputer {
    /// None of its tools is there.
    fn new() -> NewComputer {
        let library = Library::new(None);
        library.is_published();
        let installs = [(OLLAMA, FixKind::Install), (MODEL, FixKind::Install)];
        NewComputer {
            bench: Bench::new(&installs),
            tools: (TOOLS.iter().map(|name| FakeTool::new(name)))
                .chain([library.tool.clone()])
                .collect(),
            library,
        }
    }

    /// The server and the model are missing too.
    fn empty() -> NewComputer {
        let computer = NewComputer::new();
        computer.bench.checks.breaks(OLLAMA);
        computer.bench.checks.breaks(MODEL);
        computer
    }

    /// Only the library of the classifier is missing.
    fn equipped() -> NewComputer {
        let computer = NewComputer::new();
        computer.puts_all();
        computer
    }

    /// Everything but the library is there now.
    fn puts_all(&self) {
        for tool in &self.tools[..TOOLS.len()] {
            tool.put("1.0.0", Source::Found);
        }
    }

    fn start(&self) -> Host {
        let tools: Vec<&Arc<FakeTool>> = self.tools.iter().collect();
        self.bench.start_with(Opts {
            classifier: TestClassifier::Packaged(self.library.folder.path().to_owned()),
            ..with_tools(&self.bench, &tools)
        })
    }

    /// The next install of the library, and the preparation of Pi, wait for the test.
    fn hold_the_rest(&self) -> [Arc<Notify>; 2] {
        let pi = self.bench.fixture.fakes.pi.hold_next_prepare();
        [self.library.tool.hold_next_install(), pi]
    }

    /// The fix of `part` that installs it, which then works.
    async fn installs(&mut self, part: PartId) {
        let run = self.bench.run_of(part, FixKind::Install).await;
        self.bench.checks.works(part);
        run.succeeds();
    }
}

fn first(message: &EvyMessage) -> bool {
    message.subject == FIRST_START
}

fn lines(message: &EvyMessage) -> Vec<&str> {
    message
        .progress
        .as_ref()
        .map_or_default(|p| p.lines().collect())
}

/// The message once `is` holds for the lines of what is done now.
async fn doing(host: &mut Host, what: &str, is: impl Fn(&[&str]) -> bool) -> EvyMessage {
    host.fix(what, |m| first(m) && is(&lines(m))).await
}

#[tokio::test]
async fn one_message_tells_of_every_install_until_evy_is_ready() {
    let mut computer = NewComputer::empty();
    let [library, pi] = computer.hold_the_rest();
    let mut host = computer.start();
    let server = computer.bench.run_of(OLLAMA, FixKind::Install).await;
    server.progress.report("unpacking");
    computer.bench.fixture.fakes.pi.say("copying it");
    // The library is installed after the agent.
    let both = ["Installing Ollama: unpacking", "Installing Pi: copying it"];
    let shown = doing(&mut host, "both installs", |lines| lines == both).await;
    assert_eq!(shown.text, EVERYTHING);
    assert_eq!(choices(&shown), [STOP]);
    assert_eq!(fixes_in(&host.snap()).len(), 1);

    computer.bench.checks.works(OLLAMA);
    server.succeeds();
    let model = "Downloading the model EVY thinks with…";
    let later = doing(&mut host, "the model", |lines| {
        lines.first() == Some(&model)
    })
    .await;
    assert_eq!((later.id, later.text), (shown.id.clone(), shown.text));
    computer.installs(MODEL).await;
    doing(&mut host, "Pi is left", |lines| lines == [both[1]]).await;
    // What the preparation of a real agent installs.
    computer.puts_all();
    pi.notify_one();
    let last = "Installing the part that checks each step: installing it";
    doing(&mut host, "the library", |lines| lines.contains(&last)).await;
    library.notify_one();
    let over = host.fixed().await;
    assert_eq!((over.id, over.text.as_str()), (shown.id, "EVY is ready."));
    host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(host.snap().messages, []);
    computer.bench.end(host).await;
}

#[tokio::test]
async fn what_is_there_is_not_named() {
    let computer = NewComputer::equipped();
    let [library, pi] = computer.hold_the_rest();
    pi.notify_one();
    let mut host = computer.start();
    assert_eq!(host.offers(&[STOP]).await.text, LIBRARY_ONLY);
    library.notify_one();
    assert_eq!(host.fixed().await.text, "EVY is ready.");
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;

    // The next start is not the first, whatever is missing by then.
    computer.tools[1].vanish();
    let mut host = computer.start();
    host.wait_ready(RuntimeKind::Pi).await;
    let said = |e: &Event| matches!(e, Event::MessageChanged(_));
    assert!(!host.seen.iter().any(said));
    computer.bench.end(host).await;
}

#[tokio::test]
async fn a_server_that_has_no_model_gets_one_under_the_same_message() {
    let mut computer = NewComputer::equipped();
    computer.bench.checks.breaks(MODEL);
    let _rest = computer.hold_the_rest();
    let mut host = computer.start();
    let run = computer.bench.run_of(MODEL, FixKind::Install).await;
    let both = "EVY is installing its own copy of the model, and the step checker’s library to check each step.";
    let named = |m: &EvyMessage| first(m) && m.text.starts_with(both);
    host.fix("the model and the library", named).await;
    drop(run);
    host.shutdown().await;
}

#[tokio::test]
async fn an_install_that_fails_says_why() {
    let computer = NewComputer::equipped();
    computer.library.tool.fail_next_install("the site is down");
    let mut host = computer.start();
    let why = "The part that checks each step is not working: the site is down. EVY is fixing it.";
    let told = |m: &EvyMessage| m.text.lines().eq([LIBRARY_ONLY, why]);
    host.fix("why it failed", told).await;
    assert_eq!(host.fixed().await.text, "EVY is ready.");
    computer.bench.end(host).await;
}

#[tokio::test]
async fn stop_ends_every_install_until_i_let_them_go_on() {
    let mut computer = NewComputer::empty();
    let [library, _pi] = computer.hold_the_rest();
    let mut host = computer.start();
    let run = computer.bench.run_of(OLLAMA, FixKind::Install).await;
    let message = doing(&mut host, "both installs", |lines| lines.len() == 2).await;
    host.press(&message, STOP);
    let stopped = host.offers(&["go_on"]).await;
    assert!(run.end.is_closed());
    assert_eq!((&stopped.id, &stopped.progress), (&message.id, &None));
    for name in ["Ollama", "the part that checks each step", "Pi"] {
        let stopped_it = named(&of_kind(FixKind::Install).stopped, name);
        assert!(stopped.text.contains(&stopped_it), "{}", stopped.text);
    }
    assert!(
        !stopped.text.contains("EVY is installing"),
        "{}",
        stopped.text
    );

    // The library was still in line, and nothing waits for it any more.
    let failed = |s: &HostSnapshot| matches!(s.classifier, ClassifierStatus::Failed(_));
    host.wait_snap("the step checker is stopped too", failed)
        .await;

    host.press(&stopped, "go_on");
    computer.installs(OLLAMA).await;
    computer.installs(MODEL).await;
    let last = "Installing the part that checks each step: installing it";
    let going = doing(&mut host, "the library", |lines| lines.contains(&last)).await;
    assert!(!going.text.contains("not working"), "{}", going.text);
    library.notify_one();
    assert_eq!(host.fixed().await.text, "EVY is ready.");
    host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(computer.library.tool.installs(), 1);
    assert_eq!(computer.bench.holds(), json!([]));
    computer.bench.end(host).await;
}

/// The install of the server, then the download of the model.
#[tokio::test]
async fn an_install_in_hand_when_i_quit_is_made_again() {
    let mut computer = NewComputer::equipped();
    computer.bench.checks.breaks(OLLAMA);
    computer.bench.checks.breaks(MODEL);
    computer.tools[0].vanish();
    let mut ids = Vec::new();
    for part in [OLLAMA, MODEL] {
        let mut host = computer.start();
        let run = computer.bench.run_of(part, FixKind::Install).await;
        ids.push(host.offers(&[STOP]).await.id);
        host.shutdown().await;
        drop(run);

        let mut host = computer.start();
        let run = computer.bench.run_of(part, FixKind::Install).await;
        let again = host.offers(&[STOP]).await;
        assert!(!again.text.contains("not working"), "{}", again.text);
        ids.push(again.id);
        host.shutdown().await;
        drop(run);
        computer.bench.checks.works(part);
    }
    assert!(ids.iter().all(|id| *id == ids[0]), "{ids:?}");
    let mut host = computer.start();
    assert_eq!(host.fixed().await.text, "EVY is ready.");
    computer.bench.end(host).await;
}

#[tokio::test]
async fn a_first_start_that_i_quit_goes_on_in_its_message() {
    let computer = NewComputer::equipped();
    let _rest = computer.hold_the_rest();
    let mut host = computer.start();
    let message = host.offers(&[STOP]).await;
    host.shutdown().await;

    let library = computer.library.tool.hold_next_install();
    let mut host = computer.start();
    let again = host.offers(&[STOP]).await;
    assert_eq!((&again.id, &*again.text), (&message.id, LIBRARY_ONLY));
    library.notify_one();
    let over = host.fixed().await;
    assert_eq!((over.id, over.text.as_str()), (message.id, "EVY is ready."));
    computer.bench.end(host).await;
}
