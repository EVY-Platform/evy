//! The quick look and the full check of the parts that other modules own: a model server, a model,
//! the programs of an agent. The engine itself opens an agent's session (`health`), and the
//! classifier's load is its proof.

use std::path::PathBuf;

use async_trait::async_trait;
use evy_contracts::fill;
use evy_contracts::parts::{REPAIR_TEXT, SubCheck};

use crate::config::Settings;
use crate::model::check::{ModelChecks, ModelFault, ModelTarget};
use crate::model::claude::{Claude, ClaudeFault};

/// What a check is asked of: the part as it is there now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Checked {
    Server {
        address: String,
        /// Where its program was found. `None` when only the server is known.
        program: Option<PathBuf>,
    },
    Model(ModelTarget),
    /// The owner's Claude Code.
    Claude,
    /// Where the programs of an agent were found.
    Agent {
        programs: Vec<PathBuf>,
    },
}

/// Why a part does not work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckFault {
    /// Its program is not where it was found.
    Gone(PathBuf),
    Model(ModelFault),
    Claude(ClaudeFault),
    /// An agent refused to open a session, with this error.
    Session(String),
}

/// The checks of a host. The caller bounds each.
#[async_trait]
pub trait PartChecks: Send + Sync {
    /// Only reads: it creates, recovers, binds, locks and loads nothing. Gives what the part can do
    /// without, to be shown with it.
    async fn look(&self, of: &Checked) -> Result<Vec<SubCheck>, CheckFault>;

    /// Proves that the part works.
    async fn check(&self, of: &Checked) -> Result<(), CheckFault>;
}

/// The checks of this computer's parts.
#[derive(Clone, Debug)]
pub struct HostChecks {
    model: ModelChecks,
    claude: Claude,
}

impl HostChecks {
    pub fn new(settings: &Settings, claude: Claude) -> HostChecks {
        HostChecks {
            model: ModelChecks::new(settings),
            claude,
        }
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

#[async_trait]
impl PartChecks for HostChecks {
    async fn look(&self, of: &Checked) -> Result<Vec<SubCheck>, CheckFault> {
        match of {
            Checked::Server { .. } | Checked::Agent { .. } => self.check(of).await?,
            Checked::Model(target) => self.model.listed(target).await?,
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
            Checked::Model(target) => self.model.answers(target).await?,
            Checked::Claude => self.claude.answers().await?,
            Checked::Agent { programs } => there(programs).await?,
        }
        Ok(())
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
        Err(ModelFault::Refused(NO_CHECKS.to_owned()).into())
    }
}

impl From<ModelFault> for CheckFault {
    fn from(fault: ModelFault) -> CheckFault {
        CheckFault::Model(fault)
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
        let seconds = |time: &std::time::Duration| format!("{:.1}", time.as_secs_f64());
        match self {
            CheckFault::Gone(program) => {
                fill(&texts.gone, &[("program", &program.display().to_string())])
            }
            CheckFault::Model(ModelFault::Silent { address }) => {
                fill(&texts.silent, &[("address", address)])
            }
            CheckFault::Model(ModelFault::Late | ModelFault::ServerLate)
            | CheckFault::Claude(ClaudeFault::Late) => texts.late.clone(),
            CheckFault::Claude(ClaudeFault::NoProgram { program }) => {
                fill(&texts.no_claude, &[("program", program)])
            }
            CheckFault::Claude(ClaudeFault::Refused(error)) => fill(
                &texts.claude_refused,
                &[("error", error.trim_end_matches('.'))],
            ),
            CheckFault::Session(error) => fill(&texts.session, &[("error", error)]),
            CheckFault::Model(ModelFault::Refused(error)) => {
                fill(&texts.refused, &[("error", error)])
            }
            CheckFault::Model(ModelFault::NotListed { address, model }) => {
                fill(&texts.not_listed, &[("address", address), ("model", model)])
            }
            CheckFault::Model(ModelFault::WrongAnswer)
            | CheckFault::Claude(ClaudeFault::WrongAnswer | ClaudeFault::TooLong) => {
                texts.wrong_answer.clone()
            }
            CheckFault::Model(ModelFault::TooSlow { took, limit }) => {
                let values = [("took", &*seconds(took)), ("limit", &*seconds(limit))];
                fill(&texts.too_slow, &values)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::extract::State;
    use axum::http::Uri;
    use axum::{Json, Router};
    use evy_contracts::OLLAMA;
    use serde_json::{Value, json};

    use super::*;
    use crate::config::defaults::MODEL;
    use crate::deps::environment::HostEnvironment;

    type Asked = Arc<Mutex<Vec<String>>>;

    const HAS: &str = "small";

    fn checks() -> HostChecks {
        let settings = Settings::defaults();
        let nobody = HostEnvironment::from_vars([]);
        let claude = Claude::new(&settings, PathBuf::new(), nobody);
        HostChecks::new(&settings, claude)
    }

    /// As a model server that has one model, which answers the plain question.
    async fn respond(State(asked): State<Asked>, uri: Uri) -> Json<Value> {
        let paths = &OLLAMA.paths;
        let path = uri.path().to_owned();
        let answer = if path == paths.tags {
            json!({ "models": [{ "name": HAS, "model": HAS }] })
        } else if path == paths.chat {
            json!({ "message": { "content": MODEL.plain_question.answer } })
        } else {
            // What it says of itself, and of a model it loaded.
            json!({ "version": "1.0.0", "done": true })
        };
        asked.lock().unwrap().push(path);
        Json(answer)
    }

    /// Each check asks a server what its part's line of `config/parts.json` says, and no more: a
    /// look loads no model.
    #[tokio::test]
    async fn a_look_and_a_check_ask_the_server_what_their_part_needs() {
        let asked = Asked::default();
        let loopback = Settings::defaults().host().tool_bind().ip();
        let listener = tokio::net::TcpListener::bind((loopback, 0)).await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().fallback(respond).with_state(asked.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let checks = checks();
        let paths = &OLLAMA.paths;
        let server = Checked::Server {
            address: address.clone(),
            program: None,
        };
        let model = Checked::Model(ModelTarget {
            address,
            model: HAS.to_owned(),
            context: Settings::defaults().model().ollama_context(),
        });
        let mut all = Vec::new();
        for (of, looked, checked) in [
            (&server, vec![paths.version], vec![paths.version]),
            (
                &model,
                vec![paths.tags],
                vec![paths.tags, paths.generate, paths.chat],
            ),
        ] {
            assert_eq!(checks.look(of).await, Ok(Vec::new()));
            checks.check(of).await.unwrap();
            all.extend(looked.into_iter().chain(checked));
        }
        assert_eq!(*asked.lock().unwrap(), all);
    }

    #[tokio::test]
    async fn a_program_that_is_gone_fails_its_part_and_a_look_changes_nothing() {
        let folder = tempfile::tempdir().unwrap();
        let [one, two] = ["one", "two"].map(|name| folder.path().join(name));
        std::fs::write(&one, "").unwrap();
        let checks = checks();
        let agent = |programs: &[&PathBuf]| Checked::Agent {
            programs: programs.iter().map(|program| (*program).clone()).collect(),
        };
        assert_eq!(checks.look(&agent(&[&one])).await, Ok(Vec::new()));
        let gone = checks.look(&agent(&[&one, &two])).await.unwrap_err();
        assert_eq!(gone, CheckFault::Gone(two.clone()));
        assert!(gone.reason().contains(&two.display().to_string()));
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 1);

        // The server of a program that is gone is not asked.
        let server = Checked::Server {
            address: String::new(),
            program: Some(two),
        };
        assert_eq!(checks.check(&server).await, Err(gone));
    }
}
