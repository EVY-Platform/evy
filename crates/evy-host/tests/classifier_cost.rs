//! What the classifier's program costs, against the budgets of `training/permissions/experiment.json`.
//! It wants a release build and nothing else running: `cargo nextest run --release -p evy-host --test
//! classifier_cost --run-ignored only --profile classifier-cost --no-capture`, after
//! `scripts/fetch-classifier.sh`. The pre-push hook runs it.

use std::path::Path;
use std::time::{Duration, Instant};

use evy_host::engine::{MeasuredClassifier, fetched_library_dir};
use serde::Deserialize;

#[derive(Deserialize)]
struct Experiment {
    latency_budget: Latency,
    memory_budget: Memory,
}

#[derive(Deserialize)]
struct Latency {
    budget_ms_per_operation: PerOperation,
    budget_load_ms: f64,
}

#[derive(Deserialize)]
struct PerOperation {
    p95: f64,
    max: f64,
}

#[derive(Deserialize)]
struct Memory {
    budget_resident_mib: u64,
}

/// How many times every vector is scored, in `config/fixtures/host/host-replay.json`.
#[derive(Deserialize)]
struct Replay {
    cost_rounds: usize,
}

/// The packaged bundle's manifest, whose golden vectors are scored.
#[derive(Deserialize)]
struct Manifest {
    golden: Vec<Golden>,
}

#[derive(Deserialize)]
struct Golden {
    vector: Vec<String>,
}

/// The resident set of the process `pid`, in KiB.
fn resident_kib(pid: u32) -> u64 {
    let pid = sysinfo::Pid::from_u32(pid);
    let mut system = sysinfo::System::new().expect("a system monitor");
    system.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::Some(&[pid]),
        true,
        sysinfo::ProcessRefreshKind::nothing().with_memory(),
    );
    let bytes = system.process(pid).expect("the program").memory();
    assert!(bytes > 0, "the resident set was not read");
    bytes / 1024
}

fn percentile(sorted: &[Duration], p: usize) -> Duration {
    let rank = (sorted.len() * p).div_ceil(100).max(1) - 1;
    sorted[rank.min(sorted.len() - 1)]
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1e3
}

/// A start is whole: a new process that verifies the bundle, loads the library and scores the golden
/// vectors. A step is one question through the engine's own path, the queue and both pipes included. The
/// memory is all that the program has. Fails over the budget for the start, the 95th percentile or the
/// memory; the slowest call is only printed, as one interruption by the system decides it. So is the
/// first start, most of which can be the system reading the library's file for the first time.
#[tokio::test]
#[ignore = "measures time and memory in a release build; run by the pre-push hook"]
async fn classifier_cost() {
    let release = !cfg!(debug_assertions);
    assert!(
        release,
        "the budgets are for a release build: run with --release"
    );
    let experiment: Experiment = serde_json::from_str(include_str!(
        "../../../training/permissions/experiment.json"
    ))
    .unwrap();
    let Replay { cost_rounds } = serde_json::from_str(include_str!(
        "../../../config/fixtures/host/host-replay.json"
    ))
    .unwrap();
    let Manifest { golden } = serde_json::from_str(include_str!(
        "../../../config/classifier/bundle/manifest.json"
    ))
    .unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let library = fetched_library_dir(&root, evy_test_support::environment::cargo_target_dir);
    let start = async || {
        let program = env!("CARGO_BIN_EXE_evy-classifier").into();
        let started = Instant::now();
        let classifier = MeasuredClassifier::start(program, &library).await.unwrap();
        (classifier, started.elapsed())
    };

    let (first, first_start) = start().await;
    drop(first);
    let (classifier, start) = start().await;
    let pid = classifier.pid().await.unwrap();
    let after_start = resident_kib(pid);
    let mut times = Vec::with_capacity(golden.len() * cost_rounds);
    for _ in 0..cost_rounds {
        for Golden { vector } in &golden {
            let vector = vector.clone();
            let asked = Instant::now();
            classifier.score(vector).await.unwrap();
            times.push(asked.elapsed());
        }
    }
    assert_eq!(classifier.pid().await, Some(pid), "it was started again");
    let after_scoring = resident_kib(pid);
    times.sort();
    let p95 = percentile(&times, 95);

    let Latency {
        budget_ms_per_operation: step,
        budget_load_ms,
    } = experiment.latency_budget;
    let resident_mib = experiment.memory_budget.budget_resident_mib;
    println!(
        "platform {}-{}; {} vectors x {cost_rounds} rounds",
        std::env::consts::OS,
        std::env::consts::ARCH,
        golden.len(),
    );
    println!(
        "first start {:.1} ms; second start {:.1} ms (budget {budget_load_ms} ms)",
        ms(first_start),
        ms(start),
    );
    println!(
        "per step: p50 {:.3} ms, p95 {:.3} ms, max {:.3} ms (budget p95 {} ms, max {} ms)",
        ms(percentile(&times, 50)),
        ms(p95),
        ms(*times.last().unwrap()),
        step.p95,
        step.max,
    );
    println!(
        "memory: {after_start} KiB resident after the start, {after_scoring} KiB after scoring (budget {resident_mib} MiB)"
    );
    assert!(
        ms(start) <= budget_load_ms,
        "the second start took {:.1} ms, over its budget of {budget_load_ms} ms",
        ms(start),
    );
    assert!(
        ms(p95) <= step.p95,
        "the 95th percentile per step is {:.3} ms, over its budget of {} ms",
        ms(p95),
        step.p95,
    );
    for (when, resident) in [("the start", after_start), ("scoring", after_scoring)] {
        assert!(
            resident <= resident_mib * 1024,
            "after {when} the program had {resident} KiB, over the budget of {resident_mib} MiB"
        );
    }
}
