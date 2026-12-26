//! A program `evy-classifier` that misbehaves as a test's script says. The script stands where the native
//! library should be, and names the real one, which scores whatever the script leaves alone.

use std::fs::{File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};

use rustix::process::test_kill_process;
use serde::{Deserialize, Serialize};

use super::bundle;
use super::heads::{Head, LoadError, Scorer};
use super::{Loaded, native};
use crate::process_group::raw_pid;

/// How one start of the program goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Start {
    Works,
    /// It never says that it is ready.
    HangsStarting,
    /// It is ready, and never answers.
    HangsScoring,
    /// It answers once, which proves that it works, and never again.
    HangsLater,
    /// Its packaged models do not verify.
    Damaged,
    /// Its library is the pinned one, and does not open.
    Unopened,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Script {
    library: PathBuf,
    /// One for each start, the last for all that follow.
    starts: Vec<Start>,
}

/// One start of the program, as it noted it itself.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Started {
    pub pid: u32,
    /// The programs started before it that were not over yet.
    pub beside: Vec<u32>,
}

impl Script {
    /// Puts a script into `folder`, where the classifier looks for its library. `real` holds the real one.
    pub fn install(folder: &Path, real: &Path, starts: &[Start]) -> io::Result<()> {
        let file = Script::library_file()?;
        let script = Script {
            library: real.join(file),
            starts: starts.to_vec(),
        };
        std::fs::write(folder.join(file), serde_json::to_vec(&script)?)
    }

    /// The name of the library's file, wherever it is.
    pub fn library_file() -> io::Result<&'static str> {
        let (library, _) = native::this_library().map_err(io::Error::other)?;
        Ok(&library.file)
    }

    /// Every start of the program with the script in `folder`, in order.
    pub fn started(folder: &Path) -> io::Result<Vec<Started>> {
        notes(&folder.join(Script::library_file()?))
    }

    /// Whether a program with the script in `folder` began to hang.
    pub fn hangs(folder: &Path) -> io::Result<bool> {
        Ok(hangs(&folder.join(Script::library_file()?)).exists())
    }

    /// The script at `path`. `None`: there is a real library there, or nothing.
    pub(super) fn read(path: &Path) -> io::Result<Option<Script>> {
        let mut file = match File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let mut first = [0];
        if file.read(&mut first)? == 0 || first != *b"{" {
            return Ok(None);
        }
        Ok(Some(serde_json::from_slice(&std::fs::read(path)?)?))
    }

    /// Notes this start beside the script at `path`, and goes as the script says.
    pub(super) fn load(self, path: &Path) -> io::Result<Result<Loaded<impl Scorer>, LoadError>> {
        let before = notes(path)?;
        let start = (self.starts.get(before.len()).or(self.starts.last()))
            .copied()
            .ok_or_else(|| io::Error::other("a script without a start"))?;
        let alive = |pid: &u32| raw_pid(*pid).is_some_and(|pid| test_kill_process(pid).is_ok());
        let started = Started {
            pid: std::process::id(),
            beside: before.iter().map(|b| b.pid).filter(alive).collect(),
        };
        let mut note = serde_json::to_vec(&started)?;
        note.push(b'\n');
        let mut log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(notes_of(path))?;
        log.write_all(&note)?;
        let answers = match start {
            Start::HangsStarting => return Err(hang(path)),
            Start::Damaged => return Ok(Err(LoadError::Malformed("scripted".to_owned()))),
            Start::Unopened => return Ok(Err(LoadError::Opening("scripted".to_owned()))),
            Start::HangsScoring => Some(0),
            Start::HangsLater => Some(1),
            Start::Works => None,
        };
        Ok(bundle::embedded().and_then(|bundle| {
            Loaded::new(bundle, |bundle| {
                let models = native::Models::load(&self.library, bundle)?;
                Ok(Scripted {
                    models,
                    answers,
                    script: path.to_owned(),
                })
            })
        }))
    }
}

fn notes_of(script: &Path) -> PathBuf {
    script.with_extension("started")
}

fn notes(script: &Path) -> io::Result<Vec<Started>> {
    let text = match std::fs::read_to_string(notes_of(script)) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    (text.lines())
        .map(|line| Ok(serde_json::from_str(line)?))
        .collect()
}

fn hangs(script: &Path) -> PathBuf {
    script.with_extension("hangs")
}

/// As a native call that never returns: only a signal ends it. Marks beside `script` that it began, and
/// returns only why it could not.
fn hang(script: &Path) -> io::Error {
    if let Err(e) = File::create(hangs(script)) {
        return e;
    }
    loop {
        std::thread::park();
    }
}

struct Scripted {
    models: native::Models,
    /// How many vectors it scores before it hangs. `None`: it does not.
    answers: Option<usize>,
    script: PathBuf,
}

impl Scorer for Scripted {
    fn raw(&mut self, head: Head, batch: &[Vec<String>]) -> Result<Vec<f64>, String> {
        // The golden vectors come in one batch, a step alone, to one head after the other.
        if batch.len() == 1 && head == Head::ALL[0] {
            match &mut self.answers {
                Some(0) => return Err(hang(&self.script).to_string()),
                Some(left) => *left -= 1,
                None => {}
            }
        }
        self.models.raw(head, batch)
    }
}
