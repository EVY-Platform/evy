//! The labelled data of `examples/model_benchmark`, checked without a model: the host can reach
//! every outcome the cases expect, the sites are fictional and cover every subject, and the pairs of
//! messages cover every kind of message.

use std::collections::BTreeSet;

use evy_host::intent_benchmark as bench;
use serde_json::{Value, json};

#[path = "../examples/model_benchmark/cases.rs"]
#[expect(dead_code, reason = "the benchmark uses the rest")]
mod cases;
use cases::{Expected, PAGES, STEERS, cases, critical, verify};

/// Each case's scripted reference candidates give exactly the expected coverage and decision.
#[test]
fn intent_reference_gives_the_expected_host_outcome() {
    let cases = cases();
    assert!(!cases.is_empty());
    let mut wrong = Vec::new();
    for case in &cases {
        for op in &case.operations {
            let got = Expected::from(verify(case, op, &case.reference));
            if got != op.expected {
                wrong.push(json!({"case": case.id, "op": op.id, "got": got}));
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

#[test]
fn steer_pairs_cover_every_kind_of_message_in_both_splits() {
    let pairs = &STEERS.pairs;
    assert!(pairs.len() >= STEERS.least_pairs, "{}", pairs.len());
    let distinct: BTreeSet<_> = pairs.iter().map(|p| (&p.task, &p.message)).collect();
    assert_eq!(distinct.len(), pairs.len(), "a pair is there twice");
    for split in ["tune", "final"] {
        let covered: BTreeSet<_> = (pairs.iter().filter(|p| p.split == split))
            .map(|p| (p.about.as_str(), p.kind.as_str()))
            .collect();
        assert_eq!(
            covered,
            BTreeSet::from([
                ("now", "correction"),
                ("now", "addition"),
                ("now", "sequencing"),
                ("now", "quoted"),
                ("later", "sequencing"),
                ("later", "unrelated"),
                ("later", "quoted"),
                ("unsure", "acknowledgement"),
                ("unsure", "quoted"),
            ]),
            "{split}"
        );
    }
    for about in ["now", "later", "unsure"] {
        let languages: BTreeSet<&str> = (pairs.iter().filter(|p| p.about == about))
            .map(|p| p.language.as_str())
            .collect();
        assert_eq!(languages, BTreeSet::from(["en", "es", "fr"]), "{about}");
    }
}
