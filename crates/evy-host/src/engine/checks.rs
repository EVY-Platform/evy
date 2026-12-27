//! The quick look and the full check of the parts that other modules own: a model server, a model,
//! the programs of an agent. The engine itself opens an agent's session (`health`), and the
//! classifier's load is its proof.

use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use evy_contracts::fill;
use evy_contracts::model_failure::{ModelFailure, ModelQuestion};
use evy_contracts::parts::{REPAIR_TEXT, SubCheck};
use evy_contracts::runtime_names::RuntimeKind;

use super::intent::Failure;
use super::intent::contract::INTENT;
use super::intent::reader::ModelReader;
use crate::config::Settings;
use crate::deps;
use crate::deps::provider::Resolved;
use crate::model::check::{ModelChecks, ModelTarget, no_answer};
use crate::model::claude::{Claude, ClaudeFault};
use crate::runtime::browser::{server_programs, server_tool};

/// What a check is asked of: the part as it is there now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Checked {
    Server {
        address: String,
        /// Where its program was found. `None` when only the server is known.
        program: Option<PathBuf>,
    },
    /// The one EVY calls, which also has to read a request.
    EvysModel(ModelTarget),
    /// One only an agent uses.
    Model(ModelTarget),
    /// The owner's Claude Code.
    Claude,
    /// Where the programs of an agent were found, and those only its browser tools need. None of these
    /// without their server.
    Agent {
        programs: Vec<PathBuf>,
        browser: Vec<PathBuf>,
    },
}

impl Checked {
    /// The agent `kind`, which runs from `programs`.
    pub(super) fn agent(kind: RuntimeKind, programs: Vec<Resolved>) -> Checked {
        let registry = deps::registry().ok();
        let agents = (registry.and_then(|it| it.agent_tools(kind).ok())).unwrap_or_default();
        let browsers = server_programs();
        let (mut browser, programs): (Vec<Resolved>, _) =
            programs.into_iter().partition(|program| {
                let tool = program.tool.as_str();
                browsers.contains(&tool) && !agents.contains(&tool)
            });
        if browser.iter().all(|program| program.tool != server_tool()) {
            // The launch says why there are no browser tools.
            browser.clear();
        }
        let paths = |of: Vec<Resolved>| of.into_iter().map(|its| its.program).collect();
        Checked::Agent {
            programs: paths(programs),
            browser: paths(browser),
        }
    }
}

/// Why a part does not work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckFault {
    /// Its program is not where it was found.
    Gone(PathBuf),
    Model(ModelFailure),
    Claude(ClaudeFault),
    /// An agent refused to open a session, with this error.
    Session(String),
    /// It did not end within its limit.
    Late,
    /// The check itself failed, with this error.
    Broke(String),
}

/// The checks of a host. The caller bounds each.
#[async_trait]
pub trait PartChecks: Send + Sync {
    /// Only reads: it creates, recovers, binds, locks and loads nothing. Gives what the part can do
    /// without, to be shown with it.
    async fn look(&self, of: &Checked) -> Result<Vec<SubCheck>, CheckFault>;

    /// Proves that the part works.
    async fn check(&self, of: &Checked) -> Result<(), CheckFault>;

    /// The names of the models on the server at `address`. Only reads.
    async fn models(&self, address: &str) -> Result<Vec<String>, CheckFault>;
}

/// The checks of this computer's parts.
#[derive(Clone, Debug)]
pub struct HostChecks {
    settings: Settings,
    model: ModelChecks,
    claude: Claude,
}

impl HostChecks {
    pub fn new(settings: &Settings, claude: Claude) -> HostChecks {
        HostChecks {
            settings: settings.clone(),
            model: ModelChecks::new(settings),
            claude,
        }
    }

    /// The model reads a request in time, asked as it is for each message of mine.
    async fn reads(&self, target: &ModelTarget) -> Result<(), ModelFailure> {
        let ceiling = self.settings.model().timing().check_ceiling;
        let reader = ModelReader::for_check(&self.settings, target, &self.claude, ceiling);
        let ask = || async {
            let read = reader.run(&INTENT.check.message).await;
            read.map(drop)
                .map_err(|failure| unread(failure, target, ceiling))
        };
        let limit = self.settings.engine().intent.timeout;
        (self.model.in_time(ModelQuestion::Request, limit, ask)).await
    }
}

/// Why `target` did not read the request it was asked to, within `ceiling`.
fn unread(failure: Failure, target: &ModelTarget, ceiling: Duration) -> ModelFailure {
    let why = match failure {
        Failure::Unreachable => return ModelFailure::silent(&target.address),
        Failure::MissingWeights => {
            return ModelFailure::ModelMissing {
                address: target.address.clone(),
                model: target.model.clone(),
            };
        }
        Failure::Timeout => no_answer(ceiling),
        Failure::Unsupported
        | Failure::OversizedReply
        | Failure::InvalidReply
        | Failure::InvalidEvidence
        | Failure::Truncated
        | Failure::OversizedRequest => REPAIR_TEXT.reasons.wrong_shape.clone(),
    };
    ModelFailure::WrongAnswer {
        to: ModelQuestion::Request,
        why,
    }
}

/// Fails for the first program that is not there.
async fn there(programs: impl IntoIterator<Item = &PathBuf>) -> Result<(), CheckFault> {
    for program in programs {
        let file = tokio::fs::metadata(program).await;
        if !file.is_ok_and(|file| file.is_file()) {
            return Err(CheckFault::Gone(program.clone()));
        }
    }
    Ok(())
}

/// The browser tools of an agent, which run from `programs`. `None`: it has none.
async fn browser_support(programs: &[PathBuf]) -> Option<SubCheck> {
    let label = deps::registry().ok()?.label(server_tool()).ok()?;
    (!programs.is_empty()).then_some(SubCheck {
        name: label.to_owned(),
        failure: there(programs).await.err().map(|fault| fault.reason()),
    })
}

#[async_trait]
impl PartChecks for HostChecks {
    async fn look(&self, of: &Checked) -> Result<Vec<SubCheck>, CheckFault> {
        match of {
            Checked::Server { .. } => self.check(of).await?,
            Checked::Agent { browser, .. } => {
                self.check(of).await?;
                if let Some(row) = browser_support(browser).await {
                    return Ok(vec![row]);
                }
            }
            Checked::EvysModel(target) | Checked::Model(target) => {
                self.model.listed(target).await?;
            }
            Checked::Claude => drop(self.claude.program()?),
        }
        Ok(Vec::new())
    }

    async fn check(&self, of: &Checked) -> Result<(), CheckFault> {
        match of {
            Checked::Server { address, program } => {
                there(program).await?;
                self.model.server(address).await?;
            }
            Checked::EvysModel(target) => {
                self.model.answers(target).await?;
                self.reads(target).await?;
            }
            Checked::Model(target) => self.model.answers(target).await?,
            Checked::Claude => self.claude.answers().await?,
            Checked::Agent { programs, .. } => there(programs).await?,
        }
        Ok(())
    }

    async fn models(&self, address: &str) -> Result<Vec<String>, CheckFault> {
        Ok(self.model.models(address).await?)
    }
}

/// What [`EngineParts::new`](super::EngineParts::new) starts with, so that an engine nobody gave its
/// checks never says a part works.
#[cfg(feature = "test-support")]
pub(super) struct NoChecks;

#[cfg(feature = "test-support")]
const NO_CHECKS: &str = "no check";

#[cfg(feature = "test-support")]
#[async_trait]
impl PartChecks for NoChecks {
    async fn look(&self, of: &Checked) -> Result<Vec<SubCheck>, CheckFault> {
        self.check(of).await.map(|()| Vec::new())
    }

    async fn check(&self, _of: &Checked) -> Result<(), CheckFault> {
        Err(CheckFault::Broke(NO_CHECKS.to_owned()))
    }

    async fn models(&self, _address: &str) -> Result<Vec<String>, CheckFault> {
        Err(CheckFault::Broke(NO_CHECKS.to_owned()))
    }
}

impl From<ModelFailure> for CheckFault {
    fn from(failure: ModelFailure) -> CheckFault {
        CheckFault::Model(failure)
    }
}

impl From<ClaudeFault> for CheckFault {
    fn from(fault: ClaudeFault) -> CheckFault {
        CheckFault::Claude(fault)
    }
}

impl CheckFault {
    /// What to tell me, after the part's name.
    pub fn reason(&self) -> String {
        let texts = &REPAIR_TEXT.reasons;
        match self {
            CheckFault::Gone(program) => {
                fill(&texts.gone, &[("program", &program.display().to_string())])
            }
            CheckFault::Model(failure) => failure.text(),
            CheckFault::Session(error) => fill(&texts.session, &[("error", error)]),
            CheckFault::Late | CheckFault::Claude(ClaudeFault::Late) => texts.late.clone(),
            CheckFault::Broke(error) => fill(&texts.broke, &[("error", error)]),
            CheckFault::Claude(ClaudeFault::NoProgram { program }) => {
                fill(&texts.no_claude, &[("program", program)])
            }
            CheckFault::Claude(ClaudeFault::Refused(error)) => fill(
                &texts.claude_refused,
                &[("error", error.trim_end_matches('.'))],
            ),
            CheckFault::Claude(ClaudeFault::WrongAnswer | ClaudeFault::TooLong) => {
                texts.wrong_answer.clone()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::body::Bytes;
    use axum::extract::State;
    use axum::http::Uri;
    use axum::{Json, Router};
    use evy_contracts::OLLAMA;
    use evy_test_support::timing::TIMING;
    use evy_test_support::waits;
    use serde_json::{Value, json};
    use tokio::sync::Notify;
    use tokio::time::Instant;

    use super::*;
    use crate::config::defaults::MODEL;
    use crate::config::operational::Operational;
    use crate::deps::environment::HostEnvironment;
    use crate::engine::intent::Candidates;

    const HAS: &str = "small";

    /// A model server that has one model, which answers as each test says.
    struct Server {
        asked: Mutex<Vec<String>>,
        /// To the plain question, and to reading a request.
        answers: Mutex<[Value; 2]>,
        /// The readings wait for this.
        gate: Option<Notify>,
    }

    fn checks_of(settings: &Settings) -> HostChecks {
        let nobody = HostEnvironment::from_vars([]);
        let claude = Claude::new(settings, PathBuf::new(), nobody);
        HostChecks::new(settings, claude)
    }

    fn context() -> u64 {
        Settings::defaults().model().ollama_context()
    }

    async fn respond(State(server): State<Arc<Server>>, uri: Uri, body: Bytes) -> Json<Value> {
        let paths = &OLLAMA.paths;
        let path = uri.path().to_owned();
        server.asked.lock().unwrap().push(path.clone());
        let body: Value = serde_json::from_slice(&body).unwrap_or_default();
        let reads = body.get("format").is_some();
        if let Some(gate) = server.gate.as_ref().filter(|_| reads) {
            gate.notified().await;
        }
        let [plain, reading] = server.answers.lock().unwrap().clone();
        Json(if path == paths.tags {
            json!({ "models": [{ "name": HAS }] })
        } else if path == paths.ps {
            json!({ "models": [{ "name": HAS, "context_length": context() }] })
        } else if path == paths.chat {
            json!({ "message": { "content": if reads { reading } else { plain } } })
        } else {
            json!({ "version": "1.0.0" })
        })
    }

    /// A server whose answers are right, settings, and its model.
    async fn serve(
        gate: Option<Notify>,
        adjust: impl FnOnce(&mut Operational),
    ) -> (Arc<Server>, Settings, ModelTarget) {
        let nothing = Candidates::default();
        let reading = json!(serde_json::to_string(&nothing).unwrap());
        let server = Arc::new(Server {
            asked: Mutex::default(),
            answers: Mutex::new([json!(MODEL.plain_question.answer), reading]),
            gate,
        });
        let loopback = Settings::defaults().host().tool_bind().ip();
        let listener = tokio::net::TcpListener::bind((loopback, 0)).await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .fallback(respond)
            .with_state(Arc::clone(&server));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let target = ModelTarget {
            address,
            model: HAS.to_owned(),
            context: context(),
        };
        (server, Settings::defaults_with(adjust).unwrap(), target)
    }

    /// Each check asks a server what its part's line of `config/parts.json` says, and no more: a
    /// look loads no model. Only EVY's own model has to read a request.
    #[tokio::test]
    async fn a_look_and_a_check_ask_the_server_what_their_part_needs() {
        let (server, settings, target) = serve(None, |_| {}).await;
        let checks = checks_of(&settings);
        let paths = &OLLAMA.paths;
        let warm = format!("{}{}", MODEL.runtime_api_path, paths.completions);
        let its_server = Checked::Server {
            address: target.address.clone(),
            program: None,
        };
        let model = vec![paths.tags, &warm, paths.ps, paths.chat];
        let evys = [&model[..], &[paths.chat]].concat();
        for (of, looked, checked) in [
            (its_server, paths.version, vec![paths.version]),
            (Checked::Model(target.clone()), paths.tags, model),
            (Checked::EvysModel(target), paths.tags, evys),
        ] {
            assert_eq!(checks.look(&of).await, Ok(Vec::new()));
            checks.check(&of).await.unwrap();
            let asked = std::mem::take(&mut *server.asked.lock().unwrap());
            assert_eq!(asked[0], looked);
            assert_eq!(asked[1..], checked);
        }
    }

    #[tokio::test]
    async fn ready_means_both_questions_were_answered_in_time() {
        let (server, settings, target) = serve(None, |_| {}).await;
        let checks = checks_of(&settings);
        let model = Checked::EvysModel(target);
        checks.check(&model).await.unwrap();
        for (at, to) in [(1, ModelQuestion::Request), (0, ModelQuestion::Plain)] {
            server.answers.lock().unwrap()[at] = json!("five");
            let failed = checks.check(&model).await.unwrap_err();
            let CheckFault::Model(ModelFailure::WrongAnswer { to: of, .. }) = &failed else {
                panic!("{failed:?}");
            };
            assert_eq!(*of, to, "{}", failed.reason());
        }

        // The limit is the one of reading a message of mine, and the answer is waited for past it.
        let limit = TIMING.poll();
        let gate = Some(Notify::new());
        let (server, settings, target) = serve(gate, |o| o.timing.intent.timeout = limit).await;
        let checks = checks_of(&settings);
        let model = Checked::EvysModel(target);
        let chats = || {
            let asked = server.asked.lock().unwrap();
            asked
                .iter()
                .filter(|path| *path == OLLAMA.paths.chat)
                .count()
        };
        let (failed, ()) = tokio::join!(checks.check(&model), async {
            for readings in 1..=2 {
                let asked = || chats() == readings + 1;
                waits::until("the reading", TIMING.timeout(), asked).await;
                let since = Instant::now();
                waits::until("the limit", TIMING.timeout(), || since.elapsed() > limit).await;
                server.gate.as_ref().unwrap().notify_one();
            }
        });
        let Err(CheckFault::Model(ModelFailure::TooSlow {
            to,
            took,
            limit: of,
        })) = failed
        else {
            panic!("{failed:?}");
        };
        assert_eq!((to, of), (ModelQuestion::Request, limit));
        assert!(took > limit, "{took:?}");
    }

    /// Pi runs from Node.js itself, and Hermes only for its browser tools.
    #[test]
    fn what_only_the_browser_tools_need_is_not_what_the_agent_runs_from() {
        let found = |tool: &str| Resolved {
            tool: tool.to_owned(),
            program: tool.into(),
            version: None,
            source: evy_contracts::installs::Source::Found,
        };
        for (kind, node_is_its_own) in [(RuntimeKind::Pi, true), (RuntimeKind::Hermes, false)] {
            let programs = ["node", server_tool()].map(found);
            let [node, server] = programs.clone().map(|its| its.program);
            let expected = if node_is_its_own {
                (vec![node], vec![server])
            } else {
                (vec![], vec![node, server])
            };
            let Checked::Agent { programs, browser } = Checked::agent(kind, programs.into()) else {
                panic!("an agent");
            };
            assert_eq!((programs, browser), expected, "{kind}");
        }
        // Without the server, nothing here is about the browser tools.
        let node = vec![found("node")];
        let Checked::Agent { browser, .. } = Checked::agent(RuntimeKind::Hermes, node) else {
            panic!("an agent");
        };
        assert_eq!(browser, Vec::<PathBuf>::new());
    }

    #[tokio::test]
    async fn a_program_that_is_gone_fails_its_part_and_a_look_changes_nothing() {
        let folder = tempfile::tempdir().unwrap();
        let [one, two] = ["one", "two"].map(|name| folder.path().join(name));
        std::fs::write(&one, "").unwrap();
        let checks = checks_of(&Settings::defaults());
        let agent = |programs: &[&PathBuf]| Checked::Agent {
            programs: programs.iter().map(|program| (*program).clone()).collect(),
            browser: Vec::new(),
        };
        assert_eq!(checks.look(&agent(&[&one])).await, Ok(Vec::new()));
        let gone = checks.look(&agent(&[&one, &two])).await.unwrap_err();
        assert_eq!(gone, CheckFault::Gone(two.clone()));
        assert!(gone.reason().contains(&two.display().to_string()));
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 1);

        // What only its browser tools need fails no agent.
        let mut failures = Vec::new();
        for browser in [&one, &two] {
            let of = Checked::Agent {
                programs: vec![one.clone()],
                browser: vec![browser.clone()],
            };
            assert_eq!(checks.check(&of).await, Ok(()));
            let mut rows = checks.look(&of).await.unwrap();
            assert_eq!(rows.len(), 1);
            failures.push(rows.remove(0).failure);
        }
        assert_eq!(failures, [None, Some(gone.reason())]);

        // The server of a program that is gone is not asked.
        let server = Checked::Server {
            address: String::new(),
            program: Some(two),
        };
        assert_eq!(checks.check(&server).await, Err(gone));
    }
}
