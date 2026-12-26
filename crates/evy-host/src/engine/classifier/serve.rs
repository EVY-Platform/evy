//! What the program `evy-classifier` does: it loads the models, says whether they passed their checks,
//! and then answers one projected vector after the other. Everything is one line of JSON.

use std::io::{self, BufRead, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::heads::{Fault, LoadError, Scorer};
use super::{Loaded, ParityReport, bundle};
use crate::engine::policy::Prediction;

/// The first line.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Hello {
    Ready(ParityReport),
    Failed { fault: Fault, reason: String },
}

/// The line for each vector.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Answer {
    Prediction(Prediction),
    Error(String),
}

/// Loads the packaged models with the native `library`, then answers `input` on `output` until it closes.
pub fn run(library: &Path, input: impl BufRead, output: impl Write) -> io::Result<()> {
    #[cfg(feature = "test-support")]
    if let Some(script) = super::scripted::Script::read(library)? {
        return serve(script.load(library)?, input, output);
    }
    let loaded = bundle::embedded().and_then(|bundle| Loaded::native(bundle, library));
    serve(loaded, input, output)
}

fn serve<S: Scorer>(
    loaded: Result<Loaded<S>, LoadError>,
    mut input: impl BufRead,
    mut output: impl Write,
) -> io::Result<()> {
    let mut loaded = match loaded {
        Ok(loaded) => loaded,
        Err(e) => {
            let failed = Hello::Failed {
                fault: e.fault(),
                reason: e.to_string(),
            };
            say(&mut output, &failed)?;
            // EVY ends it. One that exits by itself could be killed in the middle of that.
            io::copy(&mut input, &mut io::sink())?;
            return Ok(());
        }
    };
    say(&mut output, &Hello::Ready(loaded.parity.clone()))?;
    for line in input.lines() {
        let scored = serde_json::from_str(&line?)
            .map_err(|e| format!("not a vector: {e}"))
            .and_then(|vector| loaded.score(vector));
        let answer = match scored {
            Ok(predictions) => Answer::Prediction(predictions.prediction()),
            Err(e) => Answer::Error(e),
        };
        say(&mut output, &answer)?;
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
    fn each_line_is_answered_and_a_bad_one_does_not_end_the_program() {
        let vector = &FX.predictions[0].vector;
        let expected = start(FakeScorer::new())
            .unwrap()
            .score(vector.clone())
            .unwrap()
            .prediction();
        let asked = [
            String::from("not json"),
            serde_json::to_string(&vector[1..]).unwrap(),
            serde_json::to_string(vector).unwrap(),
        ];
        let mut output = Vec::new();
        serve(
            start(FakeScorer::new()),
            asked.join("\n").as_bytes(),
            &mut output,
        )
        .unwrap();
        let said = lines(&output);
        assert_eq!(said.len(), 1 + asked.len(), "{said:?}");
        assert!(
            matches!(serde_json::from_value(said[0].clone()), Ok(Hello::Ready(_))),
            "{said:?}"
        );
        for refused in &said[1..3] {
            assert!(refused["error"].is_string(), "{refused}");
        }
        assert_eq!(
            said[3]["prediction"],
            serde_json::to_value(expected).unwrap()
        );
    }

    /// A missing library is the only fault that another library can end.
    #[test]
    fn a_program_that_cannot_load_says_which_part_is_to_blame_and_waits_for_its_end() {
        let folder = tempfile::tempdir().unwrap();
        let mut output = Vec::new();
        let mut input = &b"[]\n"[..];
        run(&folder.path().join("absent"), &mut input, &mut output).unwrap();
        assert!(input.is_empty(), "it ended before its input did");
        let said = lines(&output);
        assert_eq!(said.len(), 1, "{said:?}");
        assert_eq!(said[0]["failed"]["fault"], "library");

        let mut reversed = FakeScorer::new();
        reversed.reverse();
        let mut output = Vec::new();
        serve(start(reversed), &b""[..], &mut output).unwrap();
        assert_eq!(lines(&output)[0]["failed"]["fault"], "vectors");
    }
}
