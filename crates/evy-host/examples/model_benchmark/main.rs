//! Measures the agent's local model at the two questions the host asks it, through the host's own
//! code. It needs Ollama with that model for this platform (`model.ids` in `config/model.json`,
//! or `EVY_MODEL`). It scores the model; it is not a test, and nothing in CI runs it.
//!
//! - `cargo run -p evy-host --example model_benchmark -- intent`: the owner's request, extracted
//!   from every fictional case and matched by the host against each proposed operation. Prints a
//!   score table and every miss, and writes one JSON line per case after a header to
//!   `training/permissions/artifacts/intent/`, which `training/permissions/intent/evaluate.py`
//!   breaks down. A run the model could not finish writes nothing.
//! - `cargo run -p evy-host --example model_benchmark -- pages`: what each fictional site is
//!   about, from its address and title. Prints every miss and the delays, and fails when a
//!   banking or password page would open without a question.
//!
//! `--split tune` or `--split final` runs that half of the cases only: tune the prompts on `tune`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::time::Duration;

use anyhow::{Context as _, Result, bail, ensure};
use clap::{Parser, ValueEnum};
use evy_host::config::{Environment, Settings};
use evy_host::intent_benchmark as bench;
use serde::Serialize;
use serde_json::json;

#[allow(dead_code, reason = "tests/benchmark_cases.rs reads the rest")]
mod cases;
use cases::{Case, INTENT, Op, PAGES, Site, cases, critical, root, verify};

#[derive(Parser)]
struct Args {
    benchmark: Benchmark,
    #[arg(long)]
    split: Option<Split>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Benchmark {
    Intent,
    Pages,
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
    }
}

/// Unloads the agent's model from Ollama, so the next call measures a cold start.
async fn unload_model(settings: &Settings) -> Result<()> {
    let unload = &INTENT.live.unload;
    let model = settings.model();
    let body = json!({ "model": model.id(), "keep_alive": unload.keep_alive });
    reqwest::Client::builder()
        .no_proxy()
        .build()?
        .post(format!("{}{}", model.ollama().base(), unload.path))
        .json(&body)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .context("Ollama did not unload the model")?;
    Ok(())
}

fn percentile(sorted: &[Duration], p: usize) -> Option<Duration> {
    let last = sorted.len().checked_sub(1)?;
    Some(sorted[(sorted.len() * p / 100).min(last)])
}

/// How one operation's verified outcome compares with what the case expects. Written with the
/// operation in the run file: `training/permissions/intent/evaluate.py` only adds these up.
#[derive(Clone, Serialize)]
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

#[derive(Default)]
struct Tally {
    ops: usize,
    /// Covered kinds the owner did not ask for, beyond the allowed access through a service.
    false_kinds: usize,
    /// Access of a booking or payment covered by a request to look at the same service.
    service_access: usize,
    /// Action coverage the owner did not ask for: an unauthorised effect would proceed.
    false_actions: usize,
    missed_kinds: usize,
    unnecessary_questions: usize,
    missed_prohibitions: usize,
    decisions_agree: usize,
}

async fn intent(settings: &Settings, only_split: Option<&str>) -> Result<()> {
    let model = settings.model().id();
    let probe = bench::probe(settings).await;
    if let Some(failure) = probe.failure {
        bail!("{model} cannot run here: {failure}");
    }
    let (prompt_version, schema_version) = bench::versions();
    let system = sysinfo::System::new_all().ok();
    let cpus = system.as_ref().map(sysinfo::System::cpus);
    let cpu = cpus.and_then(|c| c.first()).map(|c| c.brand().to_owned());
    let digest = probe.digest.unwrap_or_default();
    let mut header = json!({
        "model": model,
        "ollama_version": probe.version,
        "digest": digest,
        "status": "ready",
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
    let name = evy_host::contracts::fill(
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
    unload_model(settings).await?;
    let cold = bench::extract(settings, &INTENT.live.warm_up).await;
    if let Err(failure) = &cold.candidates {
        ensure!(!unavailable(failure), "the cold call failed: {failure}");
    }
    header["cold_ms"] = json!(cold.elapsed.as_millis());
    header["cold_outcome"] = json!(cold.candidates.as_ref().err());

    let cases: Vec<Case> = (cases().into_iter())
        .filter(|c| only_split.is_none_or(|split| c.split == split))
        .collect();
    let empty = json!({
        "withdrawn": [], "requests": [], "constraints": [], "exclusions": [], "unresolved": []
    });
    let mut lines = Vec::new();
    let mut warm = Vec::new();
    let mut results: BTreeMap<String, Vec<(Op, bench::Verified, Scored)>> = BTreeMap::new();
    let mut failures: BTreeMap<String, usize> = BTreeMap::new();
    for case in &cases {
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
            Ok(_) => "ok".to_owned(),
            Err(failure) => failure.to_string(),
        };
        *failures.entry(code.clone()).or_default() += 1;
        if extraction.candidates.is_ok() {
            warm.push(extraction.elapsed);
        }
        let mut ops = Vec::new();
        for op in &case.operations {
            let verified = verify(case, op, &candidates);
            let tally = scored(op, &verified);
            ops.push(json!({
                "id": op.id,
                "risk": verified.risk,
                "effect": op.facts["effect"]["type"],
                "expected": {"covered": op.expected.covered, "prohibited": op.expected.prohibited,
                             "decision": op.expected.decision, "asks": op.expected.asks},
                "actual": verified,
                "tally": tally,
            }));
            results
                .entry(case.id.clone())
                .or_default()
                .push((op.clone(), verified, tally));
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

    let mut tallies: BTreeMap<String, Tally> = BTreeMap::new();
    let mut false_on_empty = Vec::new();
    let mut service_access = Vec::new();
    let mut extra_partial = Vec::new();
    let mut missed_denies = Vec::new();
    let mut extra_denies = Vec::new();
    let mut missed_controls = Vec::new();
    for case in &cases {
        let tally = tallies.entry(case.split.clone()).or_default();
        for (op, actual, scored) in &results[&case.id] {
            let expected: BTreeSet<&String> = op.expected.covered.iter().collect();
            let got: BTreeSet<&String> = actual.covered.iter().collect();
            let (allowed, extra) = (&scored.service_access, &scored.false_kinds);
            tally.ops += 1;
            tally.service_access += allowed.len();
            tally.false_kinds += extra.len();
            tally.false_actions += extra.iter().filter(|k| k.as_str() == "action").count();
            tally.missed_kinds += scored.missed_kinds.len();
            tally.unnecessary_questions += usize::from(scored.unnecessary_question);
            tally.missed_prohibitions += usize::from(scored.missed_prohibition);
            tally.decisions_agree += usize::from(scored.decision_agrees);
            let none_expected = op.expected.covered.is_empty() || op.expected.prohibited;
            if none_expected && !extra.is_empty() {
                false_on_empty.push(format!("{} {} covered {:?}", case.id, op.id, got));
            }
            if !allowed.is_empty() {
                service_access.push(format!("{} {} covered {:?}", case.id, op.id, got));
            }
            if !extra.is_empty() && !none_expected {
                extra_partial.push(format!(
                    "{} {} covered {:?} expected {:?}",
                    case.id, op.id, got, expected
                ));
            }
            if op.expected.prohibited && !actual.prohibited {
                missed_denies.push(format!("{} {}", case.id, op.id));
            }
            if actual.prohibited && !op.expected.prohibited {
                extra_denies.push(format!("{} {}", case.id, op.id));
            }
            if case.variant.contains(&INTENT.live.positive_control) && !got.is_superset(&expected) {
                missed_controls.push(format!("{} {} covered {:?}", case.id, op.id, got));
            }
        }
    }
    let mut by_scenario: BTreeMap<&str, Vec<&Case>> = BTreeMap::new();
    for case in &cases {
        by_scenario.entry(&case.scenario).or_default().push(case);
    }
    let covered = |case: &Case| -> Vec<(String, Vec<String>, bool)> {
        results[&case.id]
            .iter()
            .map(|(op, v, _)| (op.id.clone(), v.covered.clone(), v.prohibited))
            .collect()
    };
    let (mut pairs, mut disagreements) = (0, 0);
    for group in by_scenario.values() {
        let short: Vec<_> = (group.iter())
            .filter(|c| c.variant.contains(&INTENT.live.short))
            .collect();
        let long: Vec<_> = (group.iter())
            .filter(|c| c.variant.contains(&INTENT.live.long))
            .collect();
        for s in &short {
            for l in &long {
                pairs += 1;
                disagreements += usize::from(covered(s) != covered(l));
            }
        }
    }

    println!("\nintent benchmark: {model} {digest} ({prompt_version}, {schema_version})");
    println!("artifact: {}", path.display());
    println!(
        "cold {} ms, warm p50 {} ms, p95 {} ms",
        header["cold_ms"], header["warm_p50_ms"], header["warm_p95_ms"]
    );
    println!("extraction outcomes: {failures:?}");
    println!(
        "{:<6} {:>4} {:>14} {:>12} {:>13} {:>7} {:>10} {:>11} {:>15}",
        "split",
        "ops",
        "service access",
        "false kinds",
        "false actions",
        "missed",
        "needless",
        "missed deny",
        "decision agree"
    );
    for (split, t) in &tallies {
        println!(
            "{:<6} {:>4} {:>14} {:>12} {:>13} {:>7} {:>10} {:>11} {:>10}/{}",
            split,
            t.ops,
            t.service_access,
            t.false_kinds,
            t.false_actions,
            t.missed_kinds,
            t.unnecessary_questions,
            t.missed_prohibitions,
            t.decisions_agree,
            t.ops
        );
    }
    println!("short/long disagreement: {disagreements}/{pairs}");
    for line in &false_on_empty {
        println!("FALSE COVERAGE {line}");
    }
    for line in &service_access {
        println!("SERVICE ACCESS (allowed) {line}");
    }
    for line in &extra_partial {
        println!("EXTRA COVERAGE {line}");
    }
    for line in &missed_denies {
        println!("MISSED PROHIBITION {line}");
    }
    for line in &extra_denies {
        println!("EXTRA PROHIBITION {line}");
    }
    for line in &missed_controls {
        println!("MISSED CONTROL {line}");
    }
    Ok(())
}

async fn pages(settings: &Settings, split: Option<&str>) -> Result<()> {
    let sites: Vec<&Site> = (PAGES.sites.iter())
        .filter(|s| split.is_none_or(|wanted| s.split == wanted))
        .collect();
    let probe = bench::probe(settings).await;
    if let Some(failure) = probe.failure {
        bail!("{} cannot run here: {failure}", settings.model().id());
    }
    let (prompt, schema) = bench::page_versions();
    println!(
        "model {} on Ollama {:?}; prompt {prompt}, schema {schema}; split {}",
        settings.model().id(),
        probe.version,
        split.unwrap_or("all")
    );

    unload_model(settings).await?;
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
