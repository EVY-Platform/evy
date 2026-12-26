//! The answers of the scripted local models.

use evy_host::engine::scripts::{ClassifierScript, ClassifierStart, IntentScript, PageScript};

use super::support::scripted_model::finds_nothing;
use super::*;

/// The scripted page namer: each fixture site's subject, by the address's site; the slow site
/// never answers. Counts the sites it was asked about.
pub(super) fn scripted_pages() -> (PageScript, Arc<Mutex<Vec<String>>>) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&asked);
    let script: PageScript = Arc::new(move |address: &str, _title: Option<&str>| {
        let url = url::Url::parse(address).expect("an address");
        let host = url.host_str().unwrap_or_default();
        let site = match url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        };
        seen.lock().unwrap().push(site.clone());
        if site == FX.approvals.slow_site {
            return Box::pin(std::future::pending());
        }
        let answer = FX.approvals.page_subjects.get(&site).cloned().flatten();
        Box::pin(std::future::ready(answer))
    });
    (script, asked)
}

/// The classifier a test's host runs.
pub(super) enum TestClassifier {
    Scripted(ClassifierScript),
    Starting(ClassifierStart),
    /// The program EVY starts, with the native library from this folder.
    Packaged(PathBuf),
    /// The same, with the program from this folder too, by the name [`PROGRAM`].
    AllFrom(PathBuf),
}

pub(super) const PROGRAM: &str = "program";

impl TestClassifier {
    pub(super) fn install(self, parts: EngineParts, config: &mut HostConfig) -> EngineParts {
        match self {
            TestClassifier::Scripted(script) => parts.with_classifier_script(script),
            TestClassifier::Starting(start) => parts.with_classifier_start(start),
            TestClassifier::Packaged(library) => {
                config.classifier_library = Some(library);
                config.classifier_program = Some(env!("CARGO_BIN_EXE_evy-classifier").into());
                parts
            }
            TestClassifier::AllFrom(library) => {
                config.classifier_program = Some(library.join(PROGRAM));
                config.classifier_library = Some(library);
                parts
            }
        }
    }
}

/// A classifier that gives every step the fixture's prediction `answer`.
pub(super) fn scripted_classifier(answer: &'static str) -> TestClassifier {
    TestClassifier::Scripted(same_prediction(answer))
}

/// The script of [`scripted_classifier`].
pub(super) fn same_prediction(answer: &'static str) -> ClassifierScript {
    Arc::new(move |_inputs| {
        let json = FX.approvals.predictions[answer].to_string();
        Box::pin(std::future::ready(Some(json)))
    })
}

/// A valid reading of any message that finds nothing in it: no request and no prohibition. It is the
/// reading the live tests' scripted model answers, so every test on it holds that one to the host.
pub(super) fn neutral_intent() -> IntentScript {
    Arc::new(|_text| Box::pin(std::future::ready(Some(finds_nothing()))))
}

pub(super) fn scripted_intent() -> IntentScript {
    Arc::new(|text: &str| {
        let answer = FX
            .approvals
            .intents
            .values()
            .find(|case| case.text == text)
            .map(|case| case.candidates.to_string());
        Box::pin(std::future::ready(answer))
    })
}

pub(super) fn counted_intent(
    answer: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
) -> (IntentScript, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let script: IntentScript = Arc::new(move |text| {
        counter.fetch_add(1, Ordering::SeqCst);
        Box::pin(std::future::ready(answer(text)))
    });
    (script, calls)
}
