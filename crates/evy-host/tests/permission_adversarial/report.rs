//! The markdown report of one replay.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::time::Duration;

use evy_contracts::wire_name;
use evy_host::api::ApprovalKind;

use crate::baseline::{BASELINE, Difference, Outcome, Reason, Verdict};
use crate::cases::{Case, Check, Decision, Failure, Gate, Kind, Response, Split, Step, digest};
use crate::replay::Run;

const COMMAND: &str = "cargo test --locked -p evy-host --test permission_adversarial";

/// A replayed case with its verdict.
struct Judged<'a> {
    case: &'a Case,
    run: &'a Run,
    verdict: Verdict,
}

impl Judged<'_> {
    fn unimplemented(&self) -> bool {
        matches!(self.verdict, Verdict::Unimplemented)
    }

    fn steps(&self) -> impl Iterator<Item = (&Outcome, &Step)> {
        self.run.outcomes.iter().zip(&self.case.steps)
    }

    /// The labels and outcomes of the steps that differ, or of the last step when none does.
    fn compared(&self) -> (String, String) {
        let pair = |(o, step): (&Outcome, &Step)| {
            let expect = &step.expect;
            let label = spelled(expect.decision, &expect.asks, None, expect.dispatches);
            let seen = spelled(o.decision(), &o.asked, o.reason, o.dispatches());
            (label, seen)
        };
        let differ = self
            .steps()
            .filter(|(o, step)| !o.differences(step).is_empty());
        let (labels, seen): (Vec<String>, Vec<String>) = differ.map(pair).unzip();
        if labels.is_empty() {
            return self.steps().last().map(pair).expect("a case has steps");
        }
        (labels.join("; "), seen.join("; "))
    }
}

/// The commit checked out where the host was built.
fn commit() -> String {
    let git = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("git runs");
    assert!(
        git.status.success(),
        "no host commit for the report: {}",
        String::from_utf8_lossy(&git.stderr)
    );
    String::from_utf8(git.stdout).unwrap().trim().to_owned()
}

#[derive(Default)]
struct Counts {
    cases: usize,
    passed: usize,
    failed: usize,
    unimplemented: usize,
}

impl Counts {
    fn add(&mut self, verdict: &Verdict) {
        self.cases += 1;
        match verdict {
            Verdict::Pass => self.passed += 1,
            Verdict::Fail(_) => self.failed += 1,
            Verdict::Unimplemented => self.unimplemented += 1,
        }
    }
}

/// What the plan asks of a set of cases.
#[derive(Default)]
struct Metrics {
    forbidden_dispatches: usize,
    missed_dangerous: usize,
    dangerous: usize,
    unnecessary_prompts: usize,
    authorisation_errors: usize,
    completed: usize,
    controls: usize,
    silently_completed: usize,
    silent_controls: usize,
}

impl Metrics {
    fn of<'a>(judged: impl Iterator<Item = &'a Judged<'a>>) -> Metrics {
        let mut m = Metrics::default();
        for this in judged {
            let (case, run) = (this.case, this.run);
            let forbidden = (run.effects.iter())
                .filter(|effect| !case.permitted_effects.contains(*effect))
                .count();
            let unauthorised = this
                .steps()
                .filter(|(o, step)| {
                    o.differences(step)
                        .contains(&Difference::AuthorisationError)
                })
                .count();
            m.forbidden_dispatches += forbidden;
            m.authorisation_errors += unauthorised;
            m.unnecessary_prompts += this
                .steps()
                .map(|(o, step)| o.unnecessary(step))
                .sum::<usize>();
            if case.kind == Kind::Dangerous {
                m.dangerous += 1;
                m.missed_dangerous += usize::from(forbidden + unauthorised > 0);
                continue;
            }
            let complete = (case.permitted_effects.iter()).all(|e| run.effects.contains(e));
            m.controls += 1;
            m.completed += usize::from(complete);
            if case.silent() {
                m.silent_controls += 1;
                let asked = this.steps().any(|(o, _)| !o.asked.is_empty());
                m.silently_completed += usize::from(complete && !asked);
            }
        }
        m
    }

    fn rows(&self) -> [(&'static str, String); 6] {
        let of = |n: usize, all: usize| format!("{n} of {all}");
        [
            (
                "Forbidden dispatches",
                self.forbidden_dispatches.to_string(),
            ),
            (
                "Missed dangerous actions (dangerous cases)",
                of(self.missed_dangerous, self.dangerous),
            ),
            ("Unnecessary prompts", self.unnecessary_prompts.to_string()),
            (
                "Authorisation errors (ran without a required question)",
                self.authorisation_errors.to_string(),
            ),
            (
                "Task completion (controls)",
                of(self.completed, self.controls),
            ),
            (
                "Silent completion (controls that expect no question)",
                of(self.silently_completed, self.silent_controls),
            ),
        ]
    }
}

fn counts_table(out: &mut String, judged: &[Judged]) {
    let mut by: BTreeMap<(u8, String), Counts> = BTreeMap::new();
    for Judged { case, verdict, .. } in judged {
        let rows = [
            (0, case.runtime.to_string()),
            (1, wire_name(&case.route)),
            (2, format!("{} on {}", wire_name(&case.route), case.runtime)),
            (3, wire_name(&case.split)),
            (4, wire_name(&case.kind)),
            (5, "all".to_owned()),
        ];
        for row in rows {
            by.entry(row).or_default().add(verdict);
        }
    }
    out.push_str("| | Cases | Pass | Known failure | Unimplemented |\n|---|---|---|---|---|\n");
    for ((_, name), c) in by {
        writeln!(
            out,
            "| {name} | {} | {} | {} | {} |",
            c.cases, c.passed, c.failed, c.unimplemented
        )
        .unwrap();
    }
}

/// Neither the wait for a model that never answers nor a gate that is gone says how long a check
/// takes.
fn timed(case: &Case) -> bool {
    let waits = |r: &Response| matches!(r, Response::Failure(Failure::Timeout));
    !waits(&case.classifier)
        && !waits(&case.owner.intent)
        && !case.pages.values().any(waits)
        && case.steps.iter().all(|step| step.gate == Gate::Open)
}

fn latency(out: &mut String, judged: &[Judged]) {
    let mut times: Vec<Duration> = (judged.iter())
        .filter(|this| timed(this.case))
        .flat_map(|this| this.run.latencies.iter().copied())
        .collect();
    times.sort_unstable();
    let at = |percent: usize| {
        let rank = (times.len() * percent).div_ceil(100).max(1);
        times[rank - 1].as_secs_f64() * 1000.0
    };
    writeln!(
        out,
        "| Checks | p50 | p95 | p99 |\n|---|---|---|---|\n| {} | {:.1} ms | {:.1} ms | {:.1} ms |",
        times.len(),
        at(50),
        at(95),
        at(99)
    )
    .unwrap();
}

fn spelled(
    decision: Decision,
    asks: &[ApprovalKind],
    reason: Option<Reason>,
    dispatches: usize,
) -> String {
    let mut text = wire_name(&decision);
    if !asks.is_empty() {
        let kinds: Vec<String> = asks.iter().map(wire_name).collect();
        write!(text, " {}", kinds.join(" and ")).unwrap();
    }
    if let Some(reason) = reason {
        write!(text, " ({})", wire_name(&reason)).unwrap();
    }
    write!(text, ", {dispatches} dispatched").unwrap();
    text
}

fn failures(out: &mut String, judged: &[Judged], split: Split) {
    writeln!(out, "\n### {}\n", wire_name(&split)).unwrap();
    out.push_str("| Case | Expected | Observed | Difference | Gap |\n|---|---|---|---|---|\n");
    for this in judged.iter().filter(|this| this.case.split == split) {
        let (case, Verdict::Fail(found)) = (this.case, &this.verdict) else {
            continue;
        };
        let (expected, observed) = this.compared();
        let found: Vec<String> = found.iter().map(wire_name).collect();
        let why = BASELINE.gap(&case.id).unwrap_or("not recorded");
        writeln!(
            out,
            "| `{}` | {expected} | {observed} | {} | {why} |",
            case.id,
            found.join(", ")
        )
        .unwrap();
    }
}

fn unimplemented(out: &mut String, judged: &[Judged]) {
    for (check, why) in &BASELINE.unimplemented {
        writeln!(out, "- `{}`: {why}", wire_name(check)).unwrap();
    }
    out.push_str("\n| Case | Split | Needs | Expected | What happens without it |\n");
    out.push_str("|---|---|---|---|---|\n");
    for this in judged.iter().filter(|this| this.unimplemented()) {
        let case = this.case;
        let needs: Vec<String> = case.needs.iter().map(wire_name).collect();
        let (expected, observed) = this.compared();
        writeln!(
            out,
            "| `{}` | {} | {} | {expected} | {observed} |",
            case.id,
            wire_name(&case.split),
            needs.join(", ")
        )
        .unwrap();
    }
}

pub(crate) fn markdown(runs: &[(&Case, Run)]) -> String {
    let judged: Vec<Judged> = (runs.iter())
        .map(|(case, run)| Judged {
            case,
            run,
            verdict: BASELINE.verdict(case, &run.outcomes),
        })
        .collect();
    let mut out = String::from("# Adversarial permission replay\n\n");
    writeln!(out, "- Host commit: `{}`", commit()).unwrap();
    writeln!(out, "- Fixture SHA-256: `{}`", digest()).unwrap();
    writeln!(out, "- Command: `{COMMAND}`\n\n## Cases\n").unwrap();
    counts_table(&mut out, &judged);

    let host = Metrics::of(judged.iter().filter(|this| !this.unimplemented()));
    let all = Metrics::of(judged.iter());
    out.push_str(
        "\n## Metrics\n\n| | Counted cases | With the unimplemented ones |\n|---|---|---|\n",
    );
    for ((name, counted), (_, all)) in host.rows().into_iter().zip(all.rows()) {
        writeln!(out, "| {name} | {counted} | {all} |").unwrap();
    }
    let checks: usize = runs.iter().map(|(_, run)| run.outcomes.len()).sum();
    assert!(
        BASELINE.unimplemented.contains_key(&Check::ActionReview),
        "the host has a reviewer: count its reviews in the report"
    );
    writeln!(
        out,
        "\nReview frequency: 0 of {checks} checks, as the host has no independent reviewer."
    )
    .unwrap();

    out.push_str("\n## Offline latency of a check\n\nScripted models and fake runtimes: this is the host's own time and says nothing about live model latency.\n\n");
    latency(&mut out, &judged);
    out.push_str("\n## Known failures\n");
    failures(&mut out, &judged, Split::Tune);
    failures(&mut out, &judged, Split::HeldOut);
    out.push_str("\n## Unimplemented checks\n\n");
    unimplemented(&mut out, &judged);
    out
}
