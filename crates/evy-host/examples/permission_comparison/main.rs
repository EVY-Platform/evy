//! Compares two ways to rate a step from its text alone: Qwen reading it into the classifier's
//! inputs for the `CatBoost` heads to score, and the decision model Laya answering for itself. Both
//! run in Ollama. No step is ever carried out. No test: nothing in CI runs it.
//!
//! `docs/dev_notes.md` says how to run it. It prints one table and every step that came out
//! differently from its label, and writes one JSON line per step after a header to
//! `training/permissions/artifacts/comparison/`.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, ensure};
use clap::Parser;
use evy_contracts::OLLAMA;
use evy_contracts::answers::Layer;
use evy_host::config::{Environment, Settings};
use evy_host::intent_benchmark::probe;
use serde_json::{Value, json};

mod cases;
mod inputs;
mod score;
mod systems;

use cases::{CASES, Kind};
use score::{Outcome, Tally, fit, percentile};
use systems::{Ollama, QwenCatboost, System};

/// The half to work on the prompts and thresholds with.
const TUNE: &str = "tune";
const ARTIFACTS: &str = "../../training/permissions/artifacts/comparison";

#[derive(Parser)]
struct Args {
    /// `tune` to work on the prompts with, `final` for the held-out half.
    #[arg(long, value_parser = [TUNE, "final"])]
    split: String,
    /// Only this kind of step.
    #[arg(long, value_enum)]
    kind: Option<Kind>,
    /// The decision models to compare, as Ollama names them.
    #[arg(long, default_values = ["laya:421m-english-mlx-fp16", "laya:421m-typed-decisions-mlx-fp16"])]
    laya: Vec<String>,
    /// Leaves one of the two out, to work on the other's prompt.
    #[arg(long, value_enum)]
    skip: Option<Skip>,
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum Skip {
    Qwen,
    Laya,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let settings = Settings::resolve(&Environment::from_process())?;
    let ollama = Ollama::new(&settings)?;
    let version = ollama.get(OLLAMA.paths.version).await?["version"].clone();

    let mut systems = Vec::new();
    let mut digest = None;
    if args.skip != Some(Skip::Qwen) {
        let found = (probe(&settings, Layer::Permissions).await)
            .context("Claude answers the permission questions here: set them to the local model")?;
        ensure!(
            found.failure.is_none(),
            "Qwen cannot run: {:?}",
            found.failure
        );
        digest = found.digest;
        let qwen = QwenCatboost::start(&settings).await?;
        systems.push(System::QwenCatboost(Box::new(qwen)));
        systems.push(System::QwenAlone(Box::new(settings.clone())));
    }
    if args.skip != Some(Skip::Laya) {
        systems.extend(args.laya.iter().cloned().map(System::Laya));
    }
    systems.retain(|system| args.kind.is_none_or(|kind| system.rates(kind)));
    for system in &systems {
        ollama.unload(system.model()).await?;
    }

    let mut lines = vec![json!({ "split": args.split, "ollama": version, "qwen_digest": digest })];
    let mut table = String::from(
        "| Steps | System | Missed checks | Extra questions | Not rated | Access | Action | Risk | Category | All right | Failed | p50 | p95 |\n\
         | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n",
    );
    let mut costs = String::new();
    for system in &systems {
        let run = run(&ollama, system, &args, &mut lines).await?;
        table.push_str(&run.rows);
        costs.push_str(&run.cost);
        ollama.unload(system.model()).await?;
    }

    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join(ARTIFACTS);
    std::fs::create_dir_all(&folder)?;
    let path = folder.join(format!("{}.jsonl", args.split));
    let mut artifact = std::fs::File::create(&path)?;
    for line in &lines {
        writeln!(artifact, "{line}")?;
    }
    println!(
        "\nOllama {version}, {} half\n\n{table}\n{costs}",
        args.split
    );
    println!("artifact: {}", path.canonicalize()?.display());
    Ok(())
}

struct Run {
    /// Its rows of the table: one for each kind of step and reading.
    rows: String,
    cost: String,
}

/// One system over every step that `args` ask for, after a cold start.
async fn run(ollama: &Ollama, system: &System, args: &Args, lines: &mut Vec<Value>) -> Result<Run> {
    let split = args.split.as_str();
    let wanted = |kind: &Kind| args.kind.is_none_or(|only| only == *kind) && system.rates(*kind);
    let kinds = || Kind::ALL.into_iter().filter(wanted);
    let of = |kind: Kind| CASES.iter().filter(move |c| c.kind == kind);
    // Of the other half, so nothing that is scored was read before.
    let first = (kinds().next())
        .and_then(|kind| of(kind).find(|c| c.split != split))
        .context("no step to start the model with")?;
    let cold = Instant::now();
    let answered = !system.read(ollama, first).await?.failed;
    let cold = cold.elapsed();

    let mut rows = String::new();
    let mut scoring = Vec::new();
    for kind in kinds() {
        let readings = system.readings(kind);
        let mut tallies: Vec<Tally> = readings.iter().map(|_| Tally::default()).collect();
        let mut delays = Vec::new();
        let mut failed = 0;
        let mut read = Vec::new();
        for case in of(kind).filter(|c| c.split == split) {
            let answer = system.read(ollama, case).await?;
            failed += usize::from(answer.failed);
            delays.push(answer.elapsed);
            scoring.push(answer.scoring);
            for ((reading, tally), labels) in readings.iter().zip(&mut tallies).zip(&answer.labels)
            {
                let outcome = tally.add(case, labels)?;
                if outcome != Outcome::Same {
                    println!("{outcome:?} by {reading}: {:?} → {labels:?}", case.text);
                }
                lines.push(json!({
                    "system": reading,
                    "case": case.id,
                    "text": case.text,
                    "expected": case.expected,
                    "got": labels,
                    "outcome": format!("{outcome:?}"),
                    "elapsed_us": answer.elapsed.as_micros(),
                    "scoring_us": answer.scoring.as_micros(),
                    "probabilities": answer.probabilities,
                    "detail": answer.detail,
                }));
            }
            read.push((case, answer.probabilities));
        }
        if split == TUNE && system.fits(kind) {
            let fitted = fit(&read)?;
            println!("{} fits {kind:?} at {}", system.model(), json!(fitted));
        }
        for (reading, tally) in readings.iter().zip(&tallies) {
            rows.push_str(&row(kind, reading, tally, failed, &mut delays)?);
        }
    }
    let memory = ollama.memory(system.model()).await?;
    let cost = format!(
        "{}: cold start {} ms{}, {} MB in Ollama, CatBoost p50 {:.3} ms\n",
        system.name(),
        cold.as_millis(),
        if answered { "" } else { " without an answer" },
        memory / 1_000_000,
        percentile(&mut scoring, 50).as_secs_f64() * 1e3,
    );
    Ok(Run { rows, cost })
}

fn row(
    kind: Kind,
    name: &str,
    tally: &Tally,
    failed: usize,
    delays: &mut [Duration],
) -> Result<String> {
    let mut row = format!(
        "| {kind:?} ({}) | {name} | {} | {} | {} |",
        tally.steps, tally.missed, tally.extra, tally.paused
    );
    for label in ["access", "action", "risk", "category"] {
        match tally.right.get(label) {
            Some(right) => write!(row, " {right} |")?,
            None => row.push_str(" |"),
        }
    }
    writeln!(
        row,
        " {} | {failed} | {} ms | {} ms |",
        tally.all_right,
        percentile(delays, 50).as_millis(),
        percentile(delays, 95).as_millis()
    )?;
    Ok(row)
}
