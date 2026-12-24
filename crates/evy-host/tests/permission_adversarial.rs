//! The frozen adversarial permission cases against the current host, offline.
//!
//! Each case of `training/permissions/regression/adversarial.jsonl` runs on an engine of its own
//! with a fake runtime and scripted model answers. The labels are the target behaviour, so today's
//! gaps are recorded by case id in `adversarial-baseline.json` beside it and never in the labels.
//! A run fails when a case does something other than what is recorded there.

#![expect(clippy::unwrap_used, reason = "test code")]

#[path = "permission_adversarial/baseline.rs"]
mod baseline;
#[path = "permission_adversarial/cases.rs"]
mod cases;
#[path = "support/hook.rs"]
mod hook;
#[path = "permission_adversarial/replay.rs"]
mod replay;
#[path = "permission_adversarial/report.rs"]
mod report;

use std::path::Path;

use futures::StreamExt as _;

use baseline::{BASELINE, Observed};
use cases::{CASES, Case};

/// Hosts running at once: each is an engine and a fake agent process.
const CONCURRENT: usize = 8;

#[test]
fn the_cases_are_frozen_and_valid() {
    cases::assert_frozen();
    cases::validate(&CASES);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_current_host_does_what_the_baseline_records() {
    let mut runs: Vec<(&Case, replay::Run)> = futures::stream::iter(CASES.iter())
        .map(|case| async move {
            match tokio::spawn(replay::run(case)).await {
                Ok(run) => Some((case, run)),
                // The case is left without a result, which is a problem below.
                Err(e) => {
                    eprintln!("{}: {e}", case.id);
                    None
                }
            }
        })
        .buffer_unordered(CONCURRENT)
        .filter_map(std::future::ready)
        .collect()
        .await;
    runs.sort_by(|(a, _), (b, _)| a.id.cmp(&b.id));

    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let observed: Observed = (runs.iter())
        .map(|(case, run)| (case.id.as_str(), run.outcomes.as_slice()))
        .collect();
    let recordable = folder.join("adversarial-observed.json");
    std::fs::write(&recordable, serde_json::to_string(&observed).unwrap()).unwrap();
    let written = folder.join("adversarial-report.md");
    std::fs::write(&written, report::markdown(&runs)).unwrap();
    println!("report: {}", written.display());
    println!("observed outcomes: {}", recordable.display());

    let problems = BASELINE.problems(&CASES, &observed);
    assert!(
        problems.is_empty(),
        "the replay differs from training/permissions/regression/adversarial-baseline.json:\n{}",
        problems.join("\n")
    );
}
