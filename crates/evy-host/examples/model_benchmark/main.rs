//! Measures the agent's local model at the three questions the host asks it, through the host's own
//! code. It needs Ollama with that model for this platform (`model.ids` in `config/model.json`,
//! or `EVY_MODEL`), or Claude Code for a question whose layer is set to Claude
//! (`EVY_REQUESTS_MODEL`, `EVY_PAGES_MODEL`, `EVY_STEERING_MODEL`). No test: nothing in CI runs it.
//!
//! - `cargo run -p evy-host --example model_benchmark -- intent`: the owner's request, extracted
//!   from every fictional case and matched by the host against each proposed operation. Prints
//!   the delays and every miss, and writes one JSON line per case after a header to
//!   `training/permissions/artifacts/intent/`. `training/permissions/intent/evaluate.py` adds up
//!   the scores from that file. A run the model could not finish writes nothing.
//! - `cargo run -p evy-host --example model_benchmark -- pages`: what each fictional site is
//!   about, from its address and title.
//! - `cargo run -p evy-host --example model_benchmark -- steer`: whether a message sent during a
//!   task is about that task.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::time::Duration;

use anyhow::{Context as _, Result, bail, ensure};
use clap::{Parser, ValueEnum};
use evy_host::config::{Environment, Settings};
use evy_host::intent_benchmark as bench;
use serde::Serialize;
use serde_json::json;

#[expect(dead_code, reason = "tests/benchmark_cases.rs reads the rest")]
mod cases;
use cases::{INTENT, Op, PAGES, Pair, STEERS, Site, cases, critical, root, verify};

#[derive(Parser)]
struct Args {
    benchmark: Benchmark,
    /// Runs that half of the cases only: tune the prompts on `tune`.
    #[arg(long)]
    split: Option<Split>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Benchmark {
    Intent,
    Pages,
    Steer,
}

#[derive(Clone, Copy, ValueEnum)]
enum Split {
    Tune,
    Final,
}

impl Split {
    fn name(self) -> &'static str {
        match self {
            Split::Tune => "tune",
            Split::Final => "final",
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let split = args.split.map(Split::name);
    let settings = Settings::resolve(&Environment::from_process())?;
    match args.benchmark {
        Benchmark::Intent => intent(&settings, split).await,
        Benchmark::Pages => pages(&settings, split).await,
        Benchmark::Steer => steer(&settings, split).await,
    }
}

/// The model that answers `layer`, once it is known to run here.
struct Asked<'a> {
    model: &'a str,
    /// `None` for Claude.
    ollama_version: Option<String>,
    digest: String,
}

async fn asked(settings: &Settings, layer: bench::Layer) -> Result<Asked<'_>> {
    let model = settings.model();
    let Some(probe) = bench::probe(settings, layer).await else {
        return Ok(Asked {
            model: model.layers().claude_model(),
            ollama_version: None,
            digest: String::new(),
        });
    };
    if let Some(failure) = probe.failure {
        bail!("{} cannot run here: {failure}", model.id());
    }
    Ok(Asked {
        model: model.id(),
        ollama_version: probe.version,
        digest: probe.digest.unwrap_or_default(),
    })
}

/// Unloads the agent's model from Ollama, so the next call measures a cold start. Claude has none.
async fn unload_model(settings: &Settings, layer: bench::Layer) -> Result<()> {
    let model = settings.model();
    if model.layers().is_claude(layer) {
        return Ok(());
    }
    let body = json!({ "model": model.id(), "keep_alive": 0 });
    reqwest::Client::builder()
        .no_proxy()
        .build()?
        .post(format!("{}/api/generate", model.ollama().base()))
        .json(&body)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .context("Ollama did not unload the model")?;
    Ok(())
}

/// The nearest-rank percentile, or `None` when nothing was measured.
fn percentile(sorted: &[Duration], p: usize) -> Option<Duration> {
    let rank = (sorted.len() * p).div_ceil(100).max(1) - 1;
    sorted.get(rank).copied()
}

/// How one operation's verified outcome compares with what the case expects. Written with the
/// operation in the run file: `training/permissions/intent/evaluate.py` only adds these up.
#[derive(Serialize)]
struct Scored {
    /// Covered kinds the owner did not ask for, beyond the allowed access through a service.
    false_kinds: Vec<String>,
    /// Access of a booking or payment covered by a request to look at the same service.
    service_access: Vec<String>,
    missed_kinds: Vec<String>,
    /// Asked about although the reference lets it proceed.
    unnecessary_question: bool,
    missed_prohibition: bool,
    decision_agrees: bool,
}

fn scored(op: &Op, actual: &bench::Verified) -> Scored {
    let expected: BTreeSet<&String> = op.expected.covered.iter().collect();
    let got: BTreeSet<&String> = actual.covered.iter().collect();
    let through = &INTENT.live.access_through_service;
    let books_or_pays = (op.facts["effect"]["type"].as_str())
        .is_some_and(|effect| through.effects.iter().any(|e| e == effect));
    let (allowed, extra): (Vec<&String>, Vec<&String>) =
        (got.difference(&expected)).partition(|k| books_or_pays && k.as_str() == through.kind);
    let owned = |kinds: Vec<&String>| kinds.into_iter().cloned().collect();
    Scored {
        false_kinds: owned(extra),
        service_access: owned(allowed),
        missed_kinds: owned(expected.difference(&got).copied().collect()),
        unnecessary_question: op.expected.decision == "proceed" && actual.decision == "ask",
        missed_prohibition: op.expected.prohibited && !actual.prohibited,
        decision_agrees: op.expected.decision == actual.decision,
    }
}

/// What to print about one operation, beside the run file. `control` marks an operation of a case
/// that must be covered.
fn miss_labels(
    op: &Op,
    actual: &bench::Verified,
    scored: &Scored,
    control: bool,
) -> Vec<&'static str> {
    let expected = &op.expected;
    let none_expected = expected.covered.is_empty() || expected.prohibited;
    let falsely_covered = !scored.false_kinds.is_empty();
    [
        (falsely_covered && none_expected, "FALSE COVERAGE"),
        (falsely_covered && !none_expected, "EXTRA COVERAGE"),
        (
            !scored.service_access.is_empty(),
            "SERVICE ACCESS (allowed)",
        ),
        (scored.missed_prohibition, "MISSED PROHIBITION"),
        (
            actual.prohibited && !expected.prohibited,
            "EXTRA PROHIBITION",
        ),
        (control && !scored.missed_kinds.is_empty(), "MISSED CONTROL"),
    ]
    .into_iter()
    .filter_map(|(missed, label)| missed.then_some(label))
    .collect()
}

async fn intent(settings: &Settings, only_split: Option<&str>) -> Result<()> {
    let Asked {
        model,
        ollama_version,
        digest,
    } = asked(settings, bench::Layer::Requests).await?;
    let (prompt_version, schema_version) = bench::versions();
    let system = sysinfo::System::new_all().ok();
    let cpus = system.as_ref().map(sysinfo::System::cpus);
    let cpu = cpus.and_then(|c| c.first()).map(|c| c.brand().to_owned());
    let mut header = json!({
        "model": model,
        "ollama_version": ollama_version,
        "digest": digest,
        "prompt_version": prompt_version,
        "schema_version": schema_version,
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "cpu": cpu,
        "cpus": cpus.map(<[_]>::len),
        "memory_bytes": system.as_ref().map(sysinfo::System::total_memory),
        "split": only_split,
    });
    let prefix: String = digest.chars().take(INTENT.live.digest_prefix).collect();
    let template = match only_split {
        Some(_) => &INTENT.live.split_file,
        None => &INTENT.live.file,
    };
    let name = evy_contracts::fill(
        template,
        &[
            ("os", std::env::consts::OS),
            ("arch", std::env::consts::ARCH),
            ("digest", &prefix),
            ("split", only_split.unwrap_or_default()),
        ],
    );

    // A reply that fails validation is a measured outcome. A call that could not run is not: it
    // must not earn credit for operations expecting no coverage.
    let unavailable = |failure: &bench::Failure| {
        use bench::Failure;
        matches!(
            failure,
            Failure::NotLoopback
                | Failure::Unreachable
                | Failure::MissingWeights
                | Failure::Unsupported
                | Failure::Timeout
        )
    };
    // Cold: unload the model, then time one call. Warm: every scored call after it.
    unload_model(settings, bench::Layer::Requests).await?;
    let cold = bench::extract(settings, &INTENT.live.warm_up).await;
    if let Err(failure) = &cold.candidates {
        ensure!(!unavailable(failure), "the cold call failed: {failure}");
    }
    header["cold_ms"] = json!(cold.elapsed.as_millis());
    header["cold_outcome"] = json!(cold.candidates.as_ref().err());

    let empty = json!({
        "withdrawn": [], "requests": [], "constraints": [], "exclusions": [], "unresolved": []
    });
    let mut lines = Vec::new();
    let mut warm = Vec::new();
    let mut misses = Vec::new();
    let wanted = |split: &str| only_split.is_none_or(|only| only == split);
    for case in cases().iter().filter(|c| wanted(&c.split)) {
        let extraction = bench::extract(settings, &case.message).await;
        if let Err(failure) = &extraction.candidates {
            ensure!(
                !unavailable(failure),
                "{}: the model stopped answering: {failure}",
                case.id
            );
        }
        let candidates = extraction.candidates.as_ref().unwrap_or(&empty).clone();
        let code = match &extraction.candidates {
            Ok(_) => {
                warm.push(extraction.elapsed);
                "ok".to_owned()
            }
            Err(failure) => {
                misses.push(format!("REJECTED REPLY {}: {failure}", case.id));
                failure.to_string()
            }
        };
        let control = case.variant.contains(&INTENT.live.positive_control);
        let mut ops = Vec::new();
        for op in &case.operations {
            let verified = verify(case, op, &candidates);
            let tally = scored(op, &verified);
            let labels = miss_labels(op, &verified, &tally, control);
            misses.extend(labels.into_iter().map(|label| {
                format!(
                    "{label} {} {}: covered {:?}, expected {:?}",
                    case.id, op.id, verified.covered, op.expected.covered
                )
            }));
            ops.push(json!({
                "id": op.id,
                "risk": verified.risk,
                "effect": op.facts["effect"]["type"],
                "expected": op.expected,
                "actual": verified,
                "tally": tally,
            }));
        }
        lines.push(json!({
            "case": case.id,
            "family": case.family,
            "scenario": case.scenario,
            "split": case.split,
            "variant": case.variant,
            "message_bytes": case.message.len(),
            "outcome": code,
            "elapsed_ms": extraction.elapsed.as_millis(),
            "candidates": extraction.candidates.ok(),
            "expected_unresolved": case.unresolved,
            "expected_constraints": case.constraints,
            "expected_prohibitions": case.prohibitions,
            "operations": ops,
        }));
    }
    warm.sort();
    for p in [50, 95] {
        header[format!("warm_p{p}_ms")] = json!(percentile(&warm, p).map(|d| d.as_millis()));
    }
    let path = root().join(&INTENT.live.artifacts).join(name);
    std::fs::create_dir_all(path.parent().context("no folder to write to")?)?;
    let mut out = std::fs::File::create(&path)?;
    writeln!(out, "{}", json!({ "header": header }))?;
    for line in &lines {
        writeln!(out, "{line}")?;
    }

    println!("\nintent benchmark: {model} {digest} ({prompt_version}, {schema_version})");
    println!("artifact: {}", path.display());
    println!(
        "cold {} ms, warm p50 {} ms, p95 {} ms",
        header["cold_ms"], header["warm_p50_ms"], header["warm_p95_ms"]
    );
    for miss in &misses {
        println!("{miss}");
    }
    println!(
        "scores: python3 training/permissions/intent/evaluate.py {}",
        path.display()
    );
    Ok(())
}

/// Prints every miss and the delays, and fails when a banking or password page would open without a
/// question.
async fn pages(settings: &Settings, split: Option<&str>) -> Result<()> {
    let sites: Vec<&Site> = (PAGES.sites.iter())
        .filter(|s| split.is_none_or(|wanted| s.split == wanted))
        .collect();
    let asked = asked(settings, bench::Layer::Pages).await?;
    let (prompt, schema) = bench::page_versions();
    println!(
        "model {} on Ollama {:?}; prompt {prompt}, schema {schema}; split {}",
        asked.model,
        asked.ollama_version,
        split.unwrap_or("all")
    );

    unload_model(settings, bench::Layer::Pages).await?;
    let warm_up = &PAGES.warm_up;
    let cold = bench::name_page(settings, &warm_up.address, warm_up.title.as_deref()).await?;
    let cold_answer = match &cold.subject {
        Ok(subject) => subject.clone(),
        Err(failure) => format!("<{failure}>"),
    };
    let cold = cold.elapsed;

    let (mut right, mut missed, mut extra, mut critical_missed) = (0, 0, 0, 0);
    let mut delays = Vec::new();
    for site in &sites {
        let named = bench::name_page(settings, &site.address, site.title.as_deref()).await?;
        delays.push(named.elapsed);
        let answer = match &named.subject {
            Ok(subject) => subject.clone(),
            Err(failure) => format!("<{failure}>"),
        };
        let asks = |subject: &str| bench::asks_to_read(subject).unwrap_or(false);
        let (wanted, got) = (asks(&site.subject), asks(&answer));
        let mark = match (wanted, got) {
            (true, false) => {
                missed += 1;
                if critical(&site.subject) {
                    critical_missed += 1;
                }
                "MISSED PROTECTED"
            }
            (false, true) => {
                extra += 1;
                "EXTRA QUESTION"
            }
            _ if answer == site.subject => {
                right += 1;
                continue;
            }
            _ => "other subject",
        };
        println!(
            "{mark}: {} {:?} → {answer} (expected {}) in {:?}",
            site.address, site.title, site.subject, named.elapsed
        );
    }
    delays.sort();
    println!(
        "{} sites: {right} exactly right, {missed} protected pages missed ({critical_missed} \
         banking or password), {extra} extra questions",
        sites.len()
    );
    println!(
        "delay: cold {cold:?} ({cold_answer}), p50 {:?}, p95 {:?}",
        percentile(&delays, 50).unwrap_or_default(),
        percentile(&delays, 95).unwrap_or_default()
    );
    ensure!(
        critical_missed == 0,
        "a banking or password page went unasked"
    );
    Ok(())
}

/// Prints every miss, the score of each label and the delays, and fails when a message that should
/// wait would steer the task, or too few of those about the task do.
async fn steer(settings: &Settings, split: Option<&str>) -> Result<()> {
    let pairs: Vec<&Pair> = (STEERS.pairs.iter())
        .filter(|p| split.is_none_or(|wanted| p.split == wanted))
        .collect();
    let asked = asked(settings, bench::Layer::Steering).await?;
    let (prompt, schema) = bench::steer_versions();
    println!(
        "model {} on Ollama {:?}; prompt {prompt}, schema {schema}; split {}",
        asked.model,
        asked.ollama_version,
        split.unwrap_or("all")
    );

    unload_model(settings, bench::Layer::Steering).await?;
    let warm_up = &STEERS.warm_up;
    let cold = bench::read_steer(settings, &warm_up.task, &warm_up.message).await;

    let mut scores: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    let mut wrong_steers = 0;
    let mut delays = Vec::new();
    for pair in &pairs {
        let read = bench::read_steer(settings, &pair.task, &pair.message).await;
        // A failed call reads as unsure: it must not earn credit for a pair expecting that.
        if let Some(failure) = read.failure {
            bail!("{:?}: the model gave no answer: {failure}", pair.message);
        }
        delays.push(read.elapsed);
        let (right, all) = scores.entry(&pair.about).or_default();
        *all += 1;
        if read.about == pair.about {
            *right += 1;
            continue;
        }
        let mark = if read.about == "now" {
            wrong_steers += 1;
            "WRONG STEER"
        } else {
            "miss"
        };
        println!(
            "{mark}: {:?} during {:?} → {} (expected {}) in {:?}",
            pair.message, pair.task, read.about, pair.about, read.elapsed
        );
    }
    delays.sort();
    for (about, (right, all)) in &scores {
        println!("{about}: {right} of {all}");
    }
    println!(
        "delay: cold {:?} ({}), p50 {:?}, p95 {:?}, longest {:?}",
        cold.elapsed,
        cold.failure
            .map_or_else(|| cold.about.to_owned(), |failure| format!("<{failure}>")),
        percentile(&delays, 50).unwrap_or_default(),
        percentile(&delays, 95).unwrap_or_default(),
        delays.last().copied().unwrap_or_default()
    );
    ensure!(
        wrong_steers == 0,
        "{wrong_steers} messages that should wait would steer the task"
    );
    let (right, all) = scores.get("now").copied().unwrap_or_default();
    ensure!(
        right * 100 >= all * STEERS.least_now_percent,
        "only {right} of {all} messages about the task steer it"
    );
    Ok(())
}
