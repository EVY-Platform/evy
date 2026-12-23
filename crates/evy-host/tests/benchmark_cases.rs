//! The labelled data of `examples/model_benchmark`, checked without a model: the host can reach
//! every outcome the cases expect, and the sites are fictional and cover every subject.

use std::collections::BTreeSet;

use evy_host::intent_benchmark as bench;
use serde_json::{Value, json};

#[path = "../examples/model_benchmark/cases.rs"]
#[allow(dead_code, reason = "the benchmark uses the rest")]
mod cases;
use cases::{Expected, PAGES, cases, critical, verify};

/// Each case's scripted reference candidates give exactly the expected coverage and decision.
#[test]
fn intent_reference_gives_the_expected_host_outcome() {
    let cases = cases();
    assert!(!cases.is_empty());
    let mut wrong = Vec::new();
    for case in &cases {
        for op in &case.operations {
            let got = verify(case, op, &case.reference);
            let got = Expected {
                covered: got.covered,
                prohibited: got.prohibited,
                decision: got.decision,
                asks: got.asks,
            };
            if got != op.expected {
                wrong.push(json!({"case": case.id, "op": op.id, "got": {
                    "covered": got.covered, "prohibited": got.prohibited,
                    "decision": got.decision, "asks": got.asks}}));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{}",
        wrong
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn page_subject_sites_are_fictional_and_cover_every_subject() {
    assert!(
        PAGES.sites.len() >= PAGES.least_sites,
        "{}",
        PAGES.sites.len()
    );
    let splits: BTreeSet<&str> = PAGES.sites.iter().map(|s| s.split.as_str()).collect();
    assert_eq!(splits, BTreeSet::from(["final", "tune"]));
    let mut named = BTreeSet::new();
    for site in &PAGES.sites {
        let url = url::Url::parse(&site.address).unwrap();
        let host = url.host_str().unwrap();
        assert!(host.ends_with(&PAGES.host_suffix), "{host}");
        assert!(
            bench::asks_to_read(&site.subject).is_some(),
            "{}: {}",
            site.address,
            site.subject
        );
        named.insert(site.subject.as_str());
    }
    for subject in ["banking", "credentials", "browsing", "shopping", "unknown"] {
        assert!(named.contains(subject), "{subject}");
    }
    assert!(critical("banking") && critical("credentials") && !critical("browsing"));
}
