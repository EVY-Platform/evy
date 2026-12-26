//! EVY's side of the program `evy-classifier`: starting it, one vector after the other, and ending it.
//!
//! At most one runs for a [`Classifier`], and it is ended whenever what it says next could belong to an
//! earlier question: an answer that did not come in time, one nobody waits for any more, or one that
//! cannot be read. The next question starts another.

use std::fmt;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use async_trait::async_trait;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::{ChildStdin, ChildStdout};
use tokio::sync::{Mutex, Semaphore};
use tokio::time::timeout;

use super::bundle::CONTRACT;
use super::native::this_library;
use super::serve::{Answer, Hello};
use super::{ParityReport, Score, verified};
use crate::config::defaults::ClassifierSettings;
use crate::engine::policy::Prediction;

/// Why the program did not start. The app shows it after "EVY can't check steps".
#[derive(Debug)]
pub(crate) enum NotStarted {
    /// It is not beside EVY's own program.
    NoProgram(PathBuf),
    /// There is no native library; `script` downloads it into `folder`.
    NoLibrary { script: String, folder: PathBuf },
    /// It says that its models did not load.
    Refused(String),
    /// It said nothing for this long.
    Late(Duration),
    /// It could not be started, or ended before it was ready.
    Ended(String),
}

impl fmt::Display for NotStarted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NotStarted::NoProgram(path) => write!(
                f,
                "the step checker’s program is missing: {}",
                path.display()
            ),
            NotStarted::NoLibrary { script, folder } => write!(
                f,
                "the step checker’s library is missing. Run `{script} \"{}\"`.",
                folder.display()
            ),
            NotStarted::Refused(reason) => f.write_str(reason),
            NotStarted::Late(limit) => write!(f, "it was not ready within {limit:?}"),
            NotStarted::Ended(e) => write!(f, "it did not start: {e}"),
        }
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
    ) -> Result<Classifier, NotStarted> {
        let (library, _) = this_library().map_err(|e| NotStarted::Refused(e.to_string()))?;
        let launch = Launch {
            program,
            library: library_dir.join(&library.file),
            timeout: settings.start_timeout,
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

    pub(crate) fn describe(&self) -> String {
        self.parity.describe()
    }

    /// Asks the program, or a new one when the last was ended.
    async fn ask(&self, vector: &[String]) -> Result<Prediction, String> {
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
        match answer {
            Answer::Prediction(prediction) => Ok(prediction),
            Answer::Error(e) => Err(format!("the classifier failed: {e}")),
        }
    }
}

#[async_trait]
impl Score for Classifier {
    async fn score(&self, vector: Vec<String>) -> Result<Prediction, String> {
        Ok(Prediction {
            // The host's own word, never the program's.
            verified: verified(&vector),
            ..self.ask(&vector).await?
        })
    }

    /// The program may have to be started for it.
    fn limit(&self, settings: &ClassifierSettings) -> Duration {
        settings.start_timeout + settings.timeout
    }
}

/// A classifier that a test measures through the path of every step.
#[cfg(feature = "test-support")]
#[derive(Debug)]
pub struct Measured(Classifier);

#[cfg(feature = "test-support")]
impl Measured {
    pub async fn start(program: PathBuf, library_dir: &Path) -> Result<Measured> {
        let settings = crate::config::Settings::defaults();
        let started = Classifier::start(settings.classifier(), program, library_dir).await;
        (started.map(Measured)).map_err(|e| anyhow::anyhow!("{e}"))
    }

    pub async fn score(&self, vector: Vec<String>) -> Result<()> {
        let scored = Score::score(&self.0, vector).await;
        scored.map(drop).map_err(anyhow::Error::msg)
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
}

impl Launch {
    /// A program that is ready, and how close its scores of the golden vectors came. One that is not
    /// ready in time is ended.
    async fn start(&self) -> Result<(Program, ParityReport), NotStarted> {
        if !self.program.exists() {
            return Err(NotStarted::NoProgram(self.program.clone()));
        }
        let ended = |e: anyhow::Error| NotStarted::Ended(format!("{e:#}"));
        let mut program = Program::spawn(&self.program, &self.library).map_err(ended)?;
        let hello = timeout(self.timeout, program.line())
            .await
            .map_err(|_elapsed| NotStarted::Late(self.timeout))?
            .map_err(ended)?;
        match hello {
            Hello::Ready(parity) => Ok((program, parity)),
            Hello::Failed { .. } if !self.library.exists() => Err(NotStarted::NoLibrary {
                script: CONTRACT.fetch.script.clone(),
                folder: (self.library.parent()).map_or_else(PathBuf::new, Path::to_owned),
            }),
            Hello::Failed { reason, .. } => Err(NotStarted::Refused(reason)),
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
}

impl Program {
    fn spawn(program: &Path, library: &Path) -> Result<Program> {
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
        })
    }

    async fn ask(&mut self, vector: &[String]) -> Result<Answer> {
        let mut line = serde_json::to_vec(vector)?;
        line.push(b'\n');
        self.input.write_all(&line).await?;
        self.line().await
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
