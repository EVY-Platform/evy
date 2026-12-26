//! What EVY does with a program that answers late, badly or not at all. Each is a shell script.

use std::sync::Arc;

use evy_test_support::timing::TIMING;

use super::*;
use crate::engine::classifier::tests::FX;

/// Asks for the ready line of a program with nothing to check, and ends the script's line.
const READY: &str = r#"echo '{"ready":{"vectors":0,"max_drift":[]}}'
"#;

struct Scripted {
    folder: tempfile::TempDir,
    settings: ClassifierSettings,
}

impl Scripted {
    fn new(script: &str) -> Scripted {
        let folder = tempfile::tempdir().unwrap();
        let library = folder.path().join(&this_library().unwrap().0.file);
        std::fs::write(library, script).unwrap();
        let mut settings: ClassifierSettings =
            serde_json::from_value(FX.settings["valid"].clone()).unwrap();
        settings.start_timeout = TIMING.timeout();
        settings.timeout = TIMING.timeout();
        Scripted { folder, settings }
    }

    /// The shell runs the script that stands where the library should be.
    async fn start(&self) -> Result<Classifier, NotStarted> {
        self.start_as(PathBuf::from("/bin/sh")).await
    }

    async fn start_as(&self, program: PathBuf) -> Result<Classifier, NotStarted> {
        self.start_in(program, Seat::default()).await
    }

    async fn start_in(&self, program: PathBuf, seat: Seat) -> Result<Classifier, NotStarted> {
        Classifier::start(&self.settings, program, self.folder.path(), seat).await
    }
}

fn vector() -> Vec<String> {
    FX.predictions[0].vector.clone()
}

/// The answer to one line, which says that nothing speaks against the step but that it was not verified.
const CLEAR: &str = r#"echo '{"prediction":{"access":"clear","action":"clear","risk":null,"category":null,"verified":false}}'"#;

#[tokio::test]
async fn whether_a_step_was_verified_is_the_hosts_word() {
    let script = Scripted::new(&format!("{READY}while read -r _; do {CLEAR}; done"));
    let classifier = script.start().await.unwrap();
    assert!(verified(&vector()));
    let prediction = classifier.score(vector()).await.unwrap();
    assert!(prediction.verified);
}

/// The first program ends at its first vector, says something that is no answer, or never answers.
#[tokio::test]
async fn a_program_that_gives_no_answer_is_replaced_for_the_next_question() {
    for (first, why) in [
        ("exit 0", "it ended"),
        ("echo 'no answer'", "it said"),
        ("while read -r _; do :; done", "did not answer in time"),
    ] {
        let mut script = Scripted::new(&format!(
            "{READY}if mkdir \"$0.once\" 2>/dev/null; then read -r _; {first}; fi\n\
             while read -r _; do {CLEAR}; done"
        ));
        if why.contains("in time") {
            script.settings.timeout = TIMING.settle();
        }
        let classifier = script.start().await.unwrap();
        let failed = classifier.score(vector()).await.unwrap_err();
        assert!(failed.contains(why), "{failed}");
        let limit = classifier.limit(&script.settings);
        let prediction = timeout(limit, classifier.score(vector())).await;
        assert!(prediction.unwrap().is_ok(), "after {first}");
    }
}

#[tokio::test]
async fn an_error_is_an_answer_and_the_program_stays() {
    let script = Scripted::new(&format!(
        "{READY}read -r _; echo '{{\"error\":\"no score\"}}'; read -r _; {CLEAR}"
    ));
    let classifier = script.start().await.unwrap();
    let failed = classifier.score(vector()).await.unwrap_err();
    assert!(failed.contains("no score"), "{failed}");
    assert!(classifier.score(vector()).await.is_ok());
}

#[tokio::test]
async fn one_question_more_than_the_queue_holds_is_refused() {
    let script = Scripted::new(&format!("{READY}while read -r _; do :; done"));
    let classifier = Arc::new(script.start().await.unwrap());
    let ask = || {
        let classifier = Arc::clone(&classifier);
        async move { classifier.score(vector()).await }
    };
    let mut held = tokio::task::JoinSet::new();
    for _ in 0..=script.settings.queue {
        held.spawn(ask());
    }
    let full = || classifier.places.available_permits() == 0;
    evy_test_support::waits::until("the queue to be full", TIMING.timeout(), full).await;
    let refused = ask().await.unwrap_err();
    assert!(refused.contains("busy"), "{refused}");
    held.shutdown().await;
    assert!(
        classifier.program.lock().await.is_none(),
        "the program nobody waits for any more still runs"
    );
}

/// A step that was given up can still hold the last classifier when a fix starts the next one.
#[tokio::test]
async fn the_next_classifier_waits_for_the_program_of_the_last() {
    let script = Scripted::new(&format!("{READY}while read -r _; do :; done"));
    let (shell, seat) = (PathBuf::from("/bin/sh"), Seat::default());
    let last = script.start_in(shell.clone(), seat.clone()).await.unwrap();
    let mut next = std::pin::pin!(script.start_in(shell, seat.clone()));
    assert!(futures::poll!(&mut next).is_pending());
    assert!(last.program.lock().await.is_some());
    drop(last);
    assert!(seat.try_lock().is_err(), "the next one has the place");
    assert!(next.await.is_ok());
}

#[tokio::test]
async fn a_program_that_is_not_there_or_not_ready_is_named() {
    let mut script = Scripted::new("while read -r _; do :; done");
    script.settings.start_timeout = TIMING.settle();
    let late = script.start().await.err();
    assert!(matches!(late, Some(NotStarted::Late(_))), "{late:?}");

    let absent = script.folder.path().join("absent");
    let missing = script.start_as(absent.clone()).await.err();
    assert!(
        matches!(&missing, Some(NotStarted::NoProgram(path)) if *path == absent),
        "{missing:?}"
    );

    let script = Scripted::new("exit 0");
    let ended = script.start().await.err();
    assert!(matches!(ended, Some(NotStarted::Ended(_))), "{ended:?}");
}
