//! Claude, asked through Claude Code on the owner's own subscription (`code` in
//! `config/claude.json`), for a development build whose owner chose it for a layer.
//!
//! Each question starts the owner's own `claude` once, without tools, settings or a saved session,
//! and ends with it. EVY never reads the login: Claude Code finds and renews it itself.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::Command;

use crate::config::claude::CLAUDE;
use crate::config::defaults::{EnvTarget, MODEL};
use crate::config::{Settings, environment};
use crate::deps::environment::HostEnvironment;
use crate::deps::system::runnable;
use crate::text::head;

/// How much of what Claude Code says of a failure EVY shows.
const MAX_REASON_BYTES: usize = 300;

/// Why Claude did not answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClaudeFault {
    /// `program` is not on this computer.
    NoProgram {
        program: String,
    },
    /// In Claude Code's own words, such as that nobody is signed in.
    Refused(String),
    Late,
    /// It answered more than EVY reads.
    TooLong,
    /// What it printed is not the answer that was asked for.
    WrongAnswer,
}

/// The owner's Claude Code.
#[derive(Clone, Debug)]
pub struct Claude {
    /// What `EVY_CLAUDE` names.
    named: Option<PathBuf>,
    search_path: Vec<PathBuf>,
    owner: HostEnvironment,
    cwd: PathBuf,
    model: String,
}

/// One question: a fresh conversation of a system prompt and a user turn.
#[derive(Clone, Copy, Debug)]
pub struct Question<'a> {
    pub system: &'a str,
    pub user: &'a str,
    /// The JSON schema of the answer.
    pub schema: &'a Value,
}

/// What Claude Code prints with `--output-format json`.
#[derive(Deserialize)]
struct Printed {
    is_error: bool,
    #[serde(default)]
    result: Option<String>,
    #[serde(default)]
    structured_output: Option<Value>,
}

impl Claude {
    /// `cwd` is a folder that is there and has nothing for Claude Code to read.
    pub fn new(settings: &Settings, cwd: PathBuf, owner: HostEnvironment) -> Claude {
        let programs = settings.programs();
        let variable = environment::name(EnvTarget::ClaudeBinary);
        Claude {
            named: programs.named(variable).map(PathBuf::from),
            search_path: programs.search_path.clone(),
            owner,
            cwd,
            model: settings.model().layers().claude_model().to_owned(),
        }
    }

    /// The program as it is there now. Starts nothing.
    pub fn program(&self) -> Result<PathBuf, ClaudeFault> {
        let name = &CLAUDE.code.program;
        let found = match &self.named {
            Some(program) => Some(program.clone()).filter(|program| runnable(program)),
            None => (self.search_path.iter().map(|folder| folder.join(name)))
                .find(|program| runnable(program)),
        };
        found.ok_or_else(|| ClaudeFault::NoProgram {
            program: (self.named.as_ref()).map_or(name.clone(), |p| p.display().to_string()),
        })
    }

    /// The answer to `question`, of its schema. The program ends when `limit` is over or nobody waits
    /// for the answer any more.
    pub async fn ask(&self, question: Question<'_>, limit: Duration) -> Result<Value, ClaudeFault> {
        tokio::time::timeout(limit, self.run(question))
            .await
            .map_err(|_elapsed| ClaudeFault::Late)?
    }

    /// Claude answers a plain question. The caller bounds the whole check.
    pub async fn answers(&self) -> Result<(), ClaudeFault> {
        let plain = &MODEL.plain_question;
        let question = Question {
            system: &CLAUDE.code.plain.system,
            user: &plain.ask,
            schema: &CLAUDE.code.plain.schema,
        };
        let answer = self.run(question).await?;
        let right = (answer["answer"].as_str()).is_some_and(|said| plain.is_answered_by(said));
        right.then_some(()).ok_or(ClaudeFault::WrongAnswer)
    }

    async fn run(&self, question: Question<'_>) -> Result<Value, ClaudeFault> {
        let code = &CLAUDE.code;
        let schema = question.schema.to_string();
        let args = code.args.iter().map(|arg| match arg.as_str() {
            "{model}" => self.model.as_str(),
            "{system}" => question.system,
            "{schema}" => schema.as_str(),
            arg => arg,
        });
        let env = (self.owner.child(&code.pass, &[], &[]))
            .map_err(|e| ClaudeFault::Refused(format!("{e:#}")))?;
        let failed = |e: std::io::Error| ClaudeFault::Refused(e.to_string());
        let mut child = Command::new(self.program()?)
            .args(args)
            .current_dir(&self.cwd)
            .env_clear()
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(failed)?;
        let (Some(mut stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(ClaudeFault::WrongAnswer);
        };
        let give = async move {
            // One that ends without reading it says why in what it prints.
            match stdin.write_all(question.user.as_bytes()).await {
                Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => Err(failed(e)),
                _ => Ok(()),
            }
        };
        let ended = async { child.wait().await.map_err(failed) };
        let (stdout, stderr, (), status) =
            tokio::try_join!(read(stdout), read(stderr), give, ended)?;
        match serde_json::from_slice::<Printed>(&stdout) {
            Ok(printed) if status.success() && !printed.is_error => {
                printed.structured_output.ok_or(ClaudeFault::WrongAnswer)
            }
            Ok(printed) => Err(ClaudeFault::Refused(reason(
                &printed.result.unwrap_or_default(),
                status,
            ))),
            Err(_) if status.success() => Err(ClaudeFault::WrongAnswer),
            Err(_) => {
                let said = String::from_utf8_lossy(&stderr);
                Err(ClaudeFault::Refused(reason(&said, status)))
            }
        }
    }
}

fn reason(said: &str, status: std::process::ExitStatus) -> String {
    match said.trim() {
        "" => status.to_string(),
        said => head(said, MAX_REASON_BYTES).to_owned(),
    }
}

/// All of `from`, unless it is more than EVY reads.
async fn read(from: impl AsyncRead + Unpin) -> Result<Vec<u8>, ClaudeFault> {
    let max = CLAUDE.code.max_output_bytes;
    let mut bytes = Vec::new();
    let limit = u64::try_from(max).unwrap_or(u64::MAX).saturating_add(1);
    (from.take(limit).read_to_end(&mut bytes).await)
        .map_err(|e| ClaudeFault::Refused(e.to_string()))?;
    if bytes.len() > max {
        return Err(ClaudeFault::TooLong);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests;
