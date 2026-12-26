//! What the program `evy-classifier` does: it loads the models, says whether they passed their checks,
//! and then answers one question after the other. Everything is one line of JSON.

use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};

use rustix::process::{Signal, getpid, kill_process};
use serde::{Deserialize, Serialize};

use super::heads::{Fault, LoadError, Scorer};
use super::{Loaded, ParityReport, bundle};
use crate::engine::policy::Prediction;

/// The first line.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Hello {
    #[serde(flatten)]
    pub loaded: Loading,
    /// [`bundle::digest`] of the build this program is of. EVY starts none of another build.
    pub bundle: String,
}

/// Whether the models passed their checks.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Loading {
    Ready(ParityReport),
    Failed { fault: Fault, reason: String },
}

impl Hello {
    fn of(loaded: Loading) -> Hello {
        let bundle = bundle::digest().to_owned();
        Hello { loaded, bundle }
    }
}

/// Each line in: a projected vector.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Question {
    /// How many EVY asked this program, with this one.
    pub number: u64,
    pub vector: Vec<String>,
}

/// The line that answers a [`Question`].
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Reply {
    /// The question's, so that no reply can stand for another one's.
    pub number: u64,
    pub answer: Result<Prediction, String>,
}

/// Loads the packaged models with the native `library`, then answers this process's input on its output
/// for as long as the input is open.
pub fn run_program(library: &Path) -> io::Result<()> {
    run(library, Input::watched(), io::stdout().lock())
}

/// Loads the packaged models with the native `library`, then answers each line of `input` on `output`.
/// One that cannot load says why and ends.
fn run(
    library: &Path,
    input: impl Iterator<Item = io::Result<String>>,
    output: impl Write,
) -> io::Result<()> {
    #[cfg(feature = "test-support")]
    if let Some(script) = super::scripted::Script::read(library)? {
        return serve(script.load(library)?, input, output);
    }
    let loaded = bundle::embedded().and_then(|bundle| Loaded::native(bundle, library));
    serve(loaded, input, output)
}

/// What the program does while its input is read.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Doing {
    /// It loads or scores, in a native call that may never return.
    Works,
    WaitsForLine,
    /// The input closed: it does nothing more.
    Ends,
}

/// The lines of this process's input. A thread of their own reads them, and so sees the input close
/// whatever the program does: EVY is gone then, also when it was killed.
struct Input {
    lines: mpsc::Receiver<io::Result<String>>,
    doing: Arc<Mutex<Doing>>,
}

fn lock(doing: &Mutex<Doing>) -> MutexGuard<'_, Doing> {
    doing.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Input {
    fn watched() -> Input {
        let (sender, lines) = mpsc::channel();
        let doing = Arc::new(Mutex::new(Doing::Works));
        let seen = Arc::clone(&doing);
        std::thread::spawn(move || {
            for line in io::stdin().lines() {
                let unreadable = line.is_err();
                // The program ends by itself in both cases.
                if sender.send(line).is_err() || unreadable {
                    return;
                }
            }
            let mut doing = lock(&seen);
            if *doing == Doing::Works {
                // An exit has the library clean up, which can wait for the native call.
                kill_process(getpid(), Signal::KILL).unwrap_or_else(|_| std::process::abort());
            }
            *doing = Doing::Ends;
        });
        Input { lines, doing }
    }

    /// `None`: the input closed.
    fn now(&self, does: Doing) -> Option<()> {
        let mut doing = lock(&self.doing);
        (*doing != Doing::Ends).then(|| *doing = does)
    }
}

impl Iterator for Input {
    type Item = io::Result<String>;

    fn next(&mut self) -> Option<Self::Item> {
        self.now(Doing::WaitsForLine)?;
        let line = self.lines.recv().ok()?;
        self.now(Doing::Works)?;
        Some(line)
    }
}

fn serve<S: Scorer>(
    loaded: Result<Loaded<S>, LoadError>,
    input: impl Iterator<Item = io::Result<String>>,
    mut output: impl Write,
) -> io::Result<()> {
    let mut loaded = match loaded {
        Ok(loaded) => loaded,
        Err(e) => {
            let failed = Loading::Failed {
                fault: e.fault(),
                reason: e.to_string(),
            };
            return say(&mut output, &Hello::of(failed));
        }
    };
    let ready = Loading::Ready(loaded.parity.clone());
    say(&mut output, &Hello::of(ready))?;
    for line in input {
        // A line that is no question has no number to answer to, and ends the program.
        let Question { number, vector } = serde_json::from_str(&line?)?;
        let answer = loaded.score(vector).map(|scored| scored.prediction());
        say(&mut output, &Reply { number, answer })?;
    }
    Ok(())
}

fn say(output: &mut impl Write, line: &impl Serialize) -> io::Result<()> {
    let mut text = serde_json::to_vec(line)?;
    text.push(b'\n');
    output.write_all(&text)?;
    output.flush()
}

#[cfg(test)]
mod tests {
    use std::io::BufRead as _;
    use std::iter::empty;

    use super::*;
    use crate::engine::classifier::tests::{FX, FakeScorer, start};

    fn lines(output: &[u8]) -> Vec<serde_json::Value> {
        (output
            .split(|b| *b == b'\n')
            .filter(|line| !line.is_empty()))
        .map(|line| serde_json::from_slice(line).unwrap())
        .collect()
    }

    #[test]
    fn each_question_is_answered_with_its_number_until_a_line_is_none() {
        let vector = &FX.predictions[0].vector;
        let expected = start(FakeScorer::new())
            .unwrap()
            .score(vector.clone())
            .unwrap()
            .prediction();
        let ask = |number, vector: &[String]| {
            let vector = vector.to_vec();
            serde_json::to_string(&Question { number, vector }).unwrap()
        };
        let asked = [
            ask(7, &vector[1..]),
            ask(8, vector),
            String::from("not a question"),
            ask(9, vector),
        ];
        let mut output = Vec::new();
        let loaded = start(FakeScorer::new());
        serve(loaded, asked.join("\n").as_bytes().lines(), &mut output).unwrap_err();
        let said = lines(&output);
        assert_eq!(said.len(), 3, "{said:?}");
        let hello = Hello::deserialize(&said[0]).unwrap();
        assert!(matches!(hello.loaded, Loading::Ready(_)), "{said:?}");
        let [refused, scored] = [1, 2].map(|at| Reply::deserialize(&said[at]).unwrap());
        assert_eq!(refused.number, 7);
        assert!(refused.answer.is_err(), "{refused:?}");
        assert_eq!(scored.number, 8);
        assert_eq!(scored.answer, Ok(expected));
    }

    /// Only another library can end the first, and only another EVY the second.
    #[test]
    fn a_program_that_cannot_load_says_which_part_is_to_blame() {
        let folder = tempfile::tempdir().unwrap();
        let mut output = Vec::new();
        run(&folder.path().join("absent"), empty(), &mut output).unwrap();
        let said = lines(&output);
        assert_eq!(said.len(), 1, "{said:?}");
        assert_eq!(said[0]["failed"]["fault"], "library");

        let mut reversed = FakeScorer::new();
        reversed.reverse();
        let mut output = Vec::new();
        serve(start(reversed), empty(), &mut output).unwrap();
        assert_eq!(lines(&output)[0]["failed"]["fault"], "vectors");
    }
}
