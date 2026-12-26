//! What EVY does with a program that answers late, badly or not at all. Each is a shell script.

use std::sync::Arc;

use evy_test_support::timing::TIMING;

use super::*;
use crate::engine::classifier::tests::FX;

/// A program with nothing to check says that it is ready. After it, `asked` waits for the next question
/// and `clear` answers that one: nothing speaks against the step, but it was not verified.
const READY: &str = r#"
n=0
asked() { read -r _ && n=$((n+1)); }
clear() {
    echo '{"number":'$n',"answer":{"Ok":{"access":"clear","action":"clear","risk":null,"category":null,"verified":false}}}'
}
echo '{"bundle":"'$bundle'","ready":{"vectors":0,"max_drift":[]}}'
"#;

struct Scripted {
    folder: tempfile::TempDir,
    settings: ClassifierSettings,
}

impl Scripted {
    fn new(script: &str) -> Scripted {
        let folder = tempfile::tempdir().unwrap();
        let library = folder.path().join(&this_library().unwrap().0.file);
        let script = format!("bundle={}\n{script}", bundle::digest());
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

#[tokio::test]
async fn whether_a_step_was_verified_is_the_hosts_word() {
    let script = Scripted::new(&format!("{READY}while asked; do clear; done"));
    let classifier = script.start().await.unwrap();
    assert!(verified(&vector()));
    let prediction = classifier.score(vector()).await.unwrap();
    assert!(prediction.verified);
}

/// The first program ends at its first question, stops in the middle of its reply, says something that is
/// no reply, or answers another question.
#[tokio::test]
async fn a_program_that_gives_no_answer_is_replaced_for_the_next_question() {
    for (first, why) in [
        ("exit 0", "it ended"),
        ("printf %s \"$(clear)\"; exit 0", "it ended"),
        ("echo 'no answer'", "it said"),
        ("n=2; clear", "it answered question 2 and not 1"),
    ] {
        let script = Scripted::new(&format!(
            "{READY}if mkdir \"$0.once\" 2>/dev/null; then asked; {first}; fi\n\
             while asked; do clear; done"
        ));
        let classifier = script.start().await.unwrap();
        let failed = classifier.score(vector()).await.unwrap_err();
        assert!(failed.contains(why), "{failed}");
        assert!(classifier.score(vector()).await.is_ok(), "after {first}");
    }
}

/// The reply that is left over from one step would clear the next one.
#[tokio::test]
async fn a_second_reply_to_one_question_does_not_score_the_next() {
    let script = Scripted::new(&format!("{READY}while asked; do clear; clear; done"));
    let classifier = script.start().await.unwrap();
    assert!(classifier.score(vector()).await.is_ok());
    let failed = classifier.score(vector()).await.unwrap_err();
    assert!(
        failed.contains("it answered question 1 and not 2"),
        "{failed}"
    );
}

#[tokio::test]
async fn an_error_is_an_answer_and_the_program_stays() {
    let script = Scripted::new(&format!(
        "{READY}asked; echo '{{\"number\":1,\"answer\":{{\"Err\":\"no score\"}}}}'; asked; clear"
    ));
    let classifier = script.start().await.unwrap();
    let failed = classifier.score(vector()).await.unwrap_err();
    assert!(failed.contains("no score"), "{failed}");
    assert!(classifier.score(vector()).await.is_ok());
}

#[tokio::test]
async fn one_question_more_than_the_queue_holds_is_refused() {
    let script = Scripted::new(&format!("{READY}while asked; do :; done"));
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
    let script = Scripted::new(&format!("{READY}while asked; do :; done"));
    let (shell, seat) = (PathBuf::from("/bin/sh"), Seat::default());
    let last = script.start_in(shell.clone(), seat.clone()).await.unwrap();
    let mut next = std::pin::pin!(script.start_in(shell, seat.clone()));
    assert!(futures::poll!(&mut next).is_pending());
    assert!(last.program.lock().await.is_some());
    drop(last);
    assert!(seat.try_lock().is_err(), "the next one has the place");
    assert!(next.await.is_ok());
}

/// Whatever else it says: its models, its library and its lines can all be others.
#[tokio::test]
async fn a_program_of_another_build_is_refused() {
    for said in [
        r#"{"ready":{"vectors":0,"max_drift":[]}}"#,
        r#"{"bundle":"other","ready":{"vectors":0,"max_drift":[]}}"#,
        r#"{"bundle":"other","ready":"as another build says it"}"#,
        r#"{"bundle":"other","failed":{"fault":"library","reason":"not the pinned build"}}"#,
    ] {
        let script = Scripted::new(&format!("echo '{said}'; while read -r _; do :; done"));
        let refused = script.start().await.err();
        assert!(
            matches!(&refused, Some(NotStarted::OtherBuild(path)) if path == Path::new("/bin/sh")),
            "{refused:?}"
        );
        let cure = refused.map(|why| Unready::from(why).cure);
        let update = REPAIR_TEXT.classifier.other_build.clone();
        assert_eq!(cure, Some(Cure::Update(update)));
    }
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
