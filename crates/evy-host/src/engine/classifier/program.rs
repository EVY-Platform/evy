//! EVY's side of the program `evy-classifier`: starting it, one question after the other, and ending it.
//!
//! At most one runs for an engine. It is ended when it gives no usable reply in time or nobody waits for
//! its reply any more, and the next question starts another. A reply has the number of its question, so
//! none stands for another step's.

use std::fmt;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use async_trait::async_trait;
use evy_contracts::parts::REPAIR_TEXT;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::{ChildStdin, ChildStdout};
use tokio::sync::{Mutex, OwnedMutexGuard, Semaphore};
use tokio::time::timeout;

use super::bundle;
use super::heads::Fault;
use super::native::this_library;
use super::serve::{Hello, Loading, Question, Reply};
use super::{ParityReport, Score, verified};
use crate::config::HostConfig;
use crate::config::defaults::ClassifierSettings;
use crate::engine::policy::Prediction;

/// Held by the program that runs. Every classifier of an engine has the same one, so none starts its
/// program before the last one's is over.
pub(crate) type Seat = Arc<Mutex<()>>;

/// What can bring back a classifier that does not work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Cure {
    StartAgain,
    /// Another copy of its library.
    Library,
    /// Only another EVY, as this sentence without its full stop says.
    Update(String),
}

/// A classifier that does not work.
#[derive(Clone, Debug)]
pub(crate) struct Unready {
    /// Goes on from the part's name.
    pub reason: String,
    pub cure: Cure,
}

impl Unready {
    /// It may work the next time.
    pub(crate) fn now(reason: String) -> Unready {
        let cure = Cure::StartAgain;
        Unready { reason, cure }
    }

    /// What EVY packages is at fault.
    pub(crate) fn damaged(reason: String) -> Unready {
        let cure = Cure::Update(REPAIR_TEXT.classifier.damaged.clone());
        Unready { reason, cure }
    }
}

/// Why the program did not start.
#[derive(Debug)]
pub(crate) enum NotStarted {
    /// It is not beside EVY's own program.
    NoProgram(PathBuf),
    /// It is of another build than EVY.
    OtherBuild(PathBuf),
    /// It says that its models did not load.
    Refused { fault: Fault, reason: String },
    /// It said nothing for this long.
    Late(Duration),
    /// It could not be started, or ended before it was ready.
    Ended(String),
}

impl fmt::Display for NotStarted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NotStarted::NoProgram(path) => {
                write!(f, "its program is missing: {}", path.display())
            }
            NotStarted::OtherBuild(path) => {
                write!(
                    f,
                    "its program and EVY are not of one build: {}",
                    path.display()
                )
            }
            NotStarted::Refused { reason, .. } => f.write_str(reason),
            NotStarted::Late(limit) => write!(f, "it was not ready within {limit:?}"),
            NotStarted::Ended(e) => write!(f, "it did not start: {e}"),
        }
    }
}

impl From<NotStarted> for Unready {
    fn from(why: NotStarted) -> Unready {
        let reason = why.to_string();
        let cure = match why {
            NotStarted::NoProgram(_) => Cure::Update(REPAIR_TEXT.classifier.no_program.clone()),
            NotStarted::OtherBuild(_) => Cure::Update(REPAIR_TEXT.classifier.other_build.clone()),
            NotStarted::Refused { fault, .. } => match fault {
                Fault::Library => Cure::Library,
                // The library was the pinned one by then.
                Fault::Bundle | Fault::Vectors => return Unready::damaged(reason),
                Fault::Opening => Cure::StartAgain,
            },
            NotStarted::Late(_) | NotStarted::Ended(_) => Cure::StartAgain,
        };
        Unready { reason, cure }
    }
}

/// The classifier in its program. Dropping it ends the program.
#[derive(Debug)]
pub(crate) struct Classifier {
    launch: Launch,
    timeout: Duration,
    /// One place for each question that waits or is being answered.
    places: Semaphore,
    program: Mutex<Option<Program>>,
    parity: ParityReport,
}

impl Classifier {
    /// Starts `program` with the pinned library in `library_dir`. It is ready once it checked the packaged
    /// bundle and scored the golden vectors as they were exported.
    pub(crate) async fn start(
        settings: &ClassifierSettings,
        program: PathBuf,
        library_dir: &Path,
        seat: Seat,
    ) -> Result<Classifier, NotStarted> {
        let launch = Launch {
            program,
            library: library_in(library_dir)?,
            timeout: settings.start_timeout,
            seat,
        };
        let (program, parity) = launch.start().await?;
        Ok(Classifier {
            launch,
            timeout: settings.timeout,
            places: Semaphore::new(settings.queue + 1),
            program: Mutex::new(Some(program)),
            parity,
        })
    }

    /// [`Self::start`] with the program and the library of `config`.
    pub(crate) async fn packaged(config: &HostConfig, seat: Seat) -> Result<Classifier, Unready> {
        let settings = config.settings.classifier();
        let beside = || settings.beside_evy();
        let program = (config.classifier_program.clone()).map_or_else(beside, Ok);
        let program = program.map_err(|e| Unready::now(format!("{e:#}")))?;
        Ok(Classifier::start(settings, program, &library_dir(config), seat).await?)
    }

    /// Whether there is a file where the library of `config` should be.
    pub(crate) fn has_library(config: &HostConfig) -> bool {
        library_in(&library_dir(config)).is_ok_and(|library| library.exists())
    }

    pub(crate) fn describe(&self) -> String {
        self.parity.describe()
    }

    /// Asks the program, or a new one when the last was ended.
    async fn ask(&self, vector: Vec<String>) -> Result<Prediction, String> {
        let _place =
            (self.places.try_acquire()).map_err(|_full| String::from("the classifier is busy"))?;
        let mut kept = self.program.lock().await;
        // Out of its place while it is asked: it goes back once it has answered, and is ended when this
        // question is given up before that.
        let mut program = match kept.take() {
            Some(program) => program,
            None => (self.launch.start().await).map_err(|e| e.to_string())?.0,
        };
        let answer = timeout(self.timeout, program.ask(vector))
            .await
            .map_err(|_elapsed| String::from("the classifier did not answer in time"))?
            .map_err(|e| format!("the classifier's program: {e:#}"))?;
        *kept = Some(program);
        answer.map_err(|e| format!("the classifier failed: {e}"))
    }
}

/// The inputs of an operation that the packaged bundle has the scores of.
pub(crate) fn golden_vector() -> Result<Vec<String>, Unready> {
    let mut bundle = bundle::embedded().map_err(|e| Unready::damaged(e.to_string()))?;
    Ok(bundle.golden.swap_remove(0).vector)
}

fn library_dir(config: &HostConfig) -> PathBuf {
    let own = || config.settings.classifier().library_dir(&config.data_dir);
    config.classifier_library.clone().unwrap_or_else(own)
}

/// The pinned library of this computer in `folder`.
fn library_in(folder: &Path) -> Result<PathBuf, NotStarted> {
    match this_library() {
        Ok((library, _)) => Ok(folder.join(&library.file)),
        Err(e) => Err(NotStarted::Refused {
            fault: e.fault(),
            reason: e.to_string(),
        }),
    }
}

#[async_trait]
impl Score for Classifier {
    async fn score(&self, vector: Vec<String>) -> Result<Prediction, String> {
        // The host's own word, never the program's.
        let verified = verified(&vector);
        Ok(Prediction {
            verified,
            ..self.ask(vector).await?
        })
    }

    /// The program may have to be started for it.
    fn limit(&self, settings: &ClassifierSettings) -> Duration {
        settings.start_timeout + settings.timeout
    }
}

/// A classifier that a test or a benchmark measures through the path of every step.
#[cfg(feature = "test-support")]
#[derive(Debug)]
pub struct Measured(Classifier);

#[cfg(feature = "test-support")]
impl Measured {
    pub async fn start(program: PathBuf, library_dir: &Path) -> Result<Measured> {
        let settings = crate::config::Settings::defaults();
        let seat = Seat::default();
        let started = Classifier::start(settings.classifier(), program, library_dir, seat).await;
        (started.map(Measured)).map_err(|e| anyhow::anyhow!("{e}"))
    }

    /// What the heads say of `vector`: `access` and `action` as `flag`, `clear` or `abstain`, `risk` and
    /// `category` as their word, or null from a head that abstained.
    pub async fn score(&self, vector: Vec<String>) -> Result<serde_json::Value> {
        let scored = Score::score(&self.0, vector).await;
        Ok(serde_json::to_value(scored.map_err(anyhow::Error::msg)?)?)
    }

    /// The program that answers now.
    pub async fn pid(&self) -> Option<u32> {
        let program = self.0.program.lock().await;
        program.as_ref().map(|program| program.child.id())
    }
}

/// What starts the program.
#[derive(Debug)]
struct Launch {
    program: PathBuf,
    library: PathBuf,
    timeout: Duration,
    seat: Seat,
}

impl Launch {
    /// A program that is ready, and how close its scores of the golden vectors came. One that is not
    /// ready in time is ended.
    async fn start(&self) -> Result<(Program, ParityReport), NotStarted> {
        if !self.program.exists() {
            return Err(NotStarted::NoProgram(self.program.clone()));
        }
        let start = async {
            let seat = self.seat.clone().lock_owned().await;
            let mut program = Program::spawn(&self.program, &self.library, seat)?;
            let hello = program.hello().await?;
            anyhow::Ok((program, hello))
        };
        let (program, hello) = timeout(self.timeout, start)
            .await
            .map_err(|_elapsed| NotStarted::Late(self.timeout))?
            .map_err(|e| NotStarted::Ended(format!("{e:#}")))?;
        match hello {
            None => Err(NotStarted::OtherBuild(self.program.clone())),
            Some(Loading::Ready(parity)) => Ok((program, parity)),
            Some(Loading::Failed { fault, reason }) => Err(NotStarted::Refused { fault, reason }),
        }
    }
}

/// The running program. Dropped, it is over: it was killed and waited for, so none is left when the next
/// one starts. It starts no program itself.
#[derive(Debug)]
struct Program {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    /// How many questions it was asked.
    asked: u64,
    /// Given back after [`Drop::drop`] waited for the end of `child`.
    _seat: OwnedMutexGuard<()>,
}

impl Program {
    fn spawn(program: &Path, library: &Path, seat: OwnedMutexGuard<()>) -> Result<Program> {
        let mut child = Command::new(program)
            .arg(library)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // A Ctrl-C to EVY's terminal is for EVY alone.
            .process_group(0)
            .spawn()
            .with_context(|| format!("starting {}", program.display()))?;
        let pipes = (child.stdin.take()).zip(child.stdout.take());
        let (input, output) = pipes.expect("both are piped");
        Ok(Program {
            child,
            input: ChildStdin::from_std(input)?,
            output: BufReader::new(ChildStdout::from_std(output)?),
            asked: 0,
            _seat: seat,
        })
    }

    /// What it says first. `None`: it is of another build, so nothing else of the line is read. One that
    /// failed ends by itself, which this waits for.
    async fn hello(&mut self) -> Result<Option<Loading>> {
        let said: serde_json::Value = self.line().await?;
        if said["bundle"] != bundle::digest() {
            return Ok(None);
        }
        let Hello { loaded, .. } = serde_json::from_value(said)?;
        if let Loading::Failed { .. } = loaded {
            self.output.read_to_end(&mut Vec::new()).await?;
        }
        Ok(Some(loaded))
    }

    /// Its answer to `vector`. After an error it is not to be asked again.
    async fn ask(&mut self, vector: Vec<String>) -> Result<Result<Prediction, String>> {
        self.asked += 1;
        let number = self.asked;
        let mut line = serde_json::to_vec(&Question { number, vector })?;
        line.push(b'\n');
        self.input.write_all(&line).await?;
        let reply: Reply = self.line().await?;
        ensure!(
            reply.number == number,
            "it answered question {} and not {number}",
            reply.number
        );
        Ok(reply.answer)
    }

    async fn line<T: DeserializeOwned>(&mut self) -> Result<T> {
        let mut line = String::new();
        self.output.read_line(&mut line).await?;
        ensure!(line.ends_with('\n'), "it ended");
        serde_json::from_str(&line).with_context(|| format!("it said {line:?}"))
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        // Neither can fail for a child that nobody waited for yet.
        let ended = self.child.kill().and_then(|()| self.child.wait());
        debug_assert!(ended.is_ok(), "{ended:?}");
    }
}

#[cfg(test)]
mod tests;
