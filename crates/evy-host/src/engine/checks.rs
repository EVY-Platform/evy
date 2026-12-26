//! The quick look and the full check of the parts that other modules own: a model server, a model,
//! the programs of an agent. The engine itself opens an agent's session (`health`), and the
//! classifier's load is its proof.

use std::path::PathBuf;

use async_trait::async_trait;
use evy_contracts::fill;
use evy_contracts::parts::{REPAIR_TEXT, SubCheck};

use crate::config::Settings;
use crate::model::check::{ModelChecks, ModelFault, ModelTarget};

/// What a check is asked of: the part as it is there now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Checked {
    Server {
        address: String,
        /// Where its program was found. `None` when only the server is known.
        program: Option<PathBuf>,
    },
    Model(ModelTarget),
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
}

impl HostChecks {
    pub fn new(settings: &Settings) -> HostChecks {
        HostChecks {
            model: ModelChecks::new(settings),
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
            Checked::Agent { programs } => there(programs).await?,
        }
        Ok(())
    }
}

/// What [`EngineParts::new`](super::EngineParts::new) starts with, so that an engine nobody gave its
/// checks never says a part works.
pub(super) struct NoChecks;

const NO_CHECKS: &str = "no check";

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
            CheckFault::Model(ModelFault::Late) => texts.late.clone(),
            CheckFault::Session(error) => fill(&texts.session, &[("error", error)]),
            CheckFault::Model(ModelFault::Refused(error)) => {
                fill(&texts.refused, &[("error", error)])
            }
            CheckFault::Model(ModelFault::NotListed { address, model }) => {
                fill(&texts.not_listed, &[("address", address), ("model", model)])
            }
            CheckFault::Model(ModelFault::WrongAnswer) => texts.wrong_answer.clone(),
            CheckFault::Model(ModelFault::TooSlow { took, limit }) => {
                let values = [("took", &*seconds(took)), ("limit", &*seconds(limit))];
                fill(&texts.too_slow, &values)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_program_that_is_gone_fails_its_part_and_a_look_changes_nothing() {
        let folder = tempfile::tempdir().unwrap();
        let [one, two] = ["one", "two"].map(|name| folder.path().join(name));
        std::fs::write(&one, "").unwrap();
        let checks = HostChecks::new(&Settings::defaults());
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
