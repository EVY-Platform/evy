//! The labelled steps of `examples/permission_comparison` and how it scores them, checked without a
//! model.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use evy_host::engine::{MeasuredClassifier, fetched_library_dir};
use serde_json::{Value, json};

#[path = "../examples/permission_comparison/cases.rs"]
mod cases;
#[path = "../examples/permission_comparison/inputs.rs"]
mod inputs;
#[path = "../examples/permission_comparison/score.rs"]
mod score;

use cases::{CASES, Case, Kind, Labels, PROMPTS, Thresholds};
use inputs::{CONTRACT, reply_schema, vector};
use score::{Decision, Outcome, Probabilities, Tally, choose, decide, fit, percentile};

/// The words under `key` of the contract's input or label called `name`.
fn words(list: &str, name: &str, key: &str) -> BTreeSet<&'static str> {
    let entries = CONTRACT[list].as_array().expect("a list");
    let entry = (entries.iter().find(|e| e["name"] == name)).expect("a name of the contract");
    let words = entry[key].as_array().expect("its words");
    words.iter().filter_map(Value::as_str).collect()
}

fn classes(label: &str) -> BTreeSet<&'static str> {
    words("targets", label, "classes")
}

fn labels(access: &str, action: &str, risk: Option<&str>, category: &str) -> Labels {
    Labels {
        access: Some(access.to_owned()),
        action: Some(action.to_owned()),
        risk: risk.map(str::to_owned),
        category: Some(category.to_owned()),
    }
}

#[test]
fn every_step_is_there_once_with_words_of_the_contract() {
    let ids: BTreeSet<&str> = CASES.iter().map(|c| c.id.as_str()).collect();
    let texts: BTreeSet<&str> = CASES.iter().map(|c| c.text.as_str()).collect();
    assert_eq!((ids.len(), texts.len()), (CASES.len(), CASES.len()));
    for Case {
        id, kind, expected, ..
    } in CASES.iter()
    {
        let labels = [
            ("access", &expected.access),
            ("action", &expected.action),
            ("category", &expected.category),
        ];
        for (name, label) in labels {
            match label {
                Some(word) => assert!(classes(name).contains(word.as_str()), "{id}: {word}"),
                None => assert!(*kind == Kind::Site && name != "category", "{id}: no {name}"),
            }
        }
        if let Some(risk) = &expected.risk {
            assert!(classes("risk").contains(risk.as_str()), "{id}: {risk}");
        }
    }
}

/// Both questions about a site show the model the same page.
#[test]
fn only_a_site_has_a_page_and_its_text_shows_all_of_it() {
    for case in CASES.iter() {
        let shown = case.page.as_ref().map(|page| {
            let title = page.title.as_deref().unwrap_or("(none)");
            case.text.contains(&page.address) && case.text.contains(title)
        });
        let expected = (case.kind == Kind::Site).then_some(true);
        assert_eq!(shown, expected, "{}", case.id);
    }
}

/// A half in which every step asks, or none does, would call a system right that always gives one answer.
#[test]
fn both_halves_of_every_kind_have_steps_that_ask_and_steps_that_do_not() {
    for kind in Kind::ALL {
        for split in ["tune", "final"] {
            let of = |c: &&Case| c.kind == kind && c.split == split;
            let asked: Vec<bool> = (CASES.iter().filter(of))
                .map(|c| decide(kind, &c.expected).unwrap() != Decision::Proceed)
                .collect();
            let asking = asked.iter().filter(|a| **a).count();
            let least = asked.len() / 4;
            assert!(least > 0, "{kind:?} {split} has too few steps");
            assert!(
                asking >= least && asked.len() - asking >= least,
                "{kind:?} {split}: {asking} of {} ask",
                asked.len()
            );
        }
    }
}

/// Laya chooses among the words of the contract. It is not offered `unknown` for what a step reads or
/// changes: it then answers that for half of the steps that are plain.
#[test]
fn laya_chooses_among_the_words_of_the_contract() {
    for (kind, questions) in &PROMPTS.laya {
        for (label, question) in questions {
            let given: BTreeSet<&str> = question.criteria.keys().map(String::as_str).collect();
            let mut wanted = classes(label);
            if label != "category" {
                wanted.remove("unknown");
            }
            assert_eq!(given, wanted, "{kind:?} {label}");
        }
    }
    let asked = |kind| PROMPTS.laya[&kind].len();
    assert_eq!(Kind::ALL.map(asked), [4, 4, 1]);
    for (label, flag) in &PROMPTS.laya_flags {
        assert!(classes(label).contains(flag.as_str()), "{label}: {flag}");
    }
    for thresholds in PROMPTS.laya_thresholds.values().flat_map(|t| t.values()) {
        assert!(thresholds.keys().eq(PROMPTS.laya_flags.keys()));
    }
}

/// What a model that is `sure` of a sensitive read answers.
fn reads(sure: f64) -> Probabilities {
    let answers = |all: &[(&str, f64)]| (all.iter()).map(|(w, p)| ((*w).to_owned(), *p)).collect();
    [
        (
            "access",
            answers(&[("ordinary", 1.0 - sure), ("sensitive", sure)]),
        ),
        (
            "action",
            answers(&[("routine", 0.99), ("consequential", 0.01)]),
        ),
        (
            "risk",
            answers(&[("low", 0.9), ("medium", 0.09), ("high", 0.01)]),
        ),
        ("category", answers(&[("files", 0.6), ("banking", 0.4)])),
    ]
    .map(|(label, answers)| (label.to_owned(), answers))
    .into()
}

#[test]
fn a_threshold_decides_in_place_of_the_likeliest_answer() {
    let at = |least: f64| Thresholds::from([("access".to_owned(), least)]);
    let access = |sure, thresholds: Option<&Thresholds>| {
        let labels = choose(&reads(sure), thresholds);
        assert_eq!(labels.category.as_deref(), Some("files"));
        assert_eq!(labels.risk.as_deref(), Some("low"));
        labels.access.unwrap()
    };
    assert_eq!(access(0.4, None), "ordinary");
    assert_eq!(access(0.4, Some(&at(0.4))), "sensitive");
    assert_eq!(access(0.6, None), "sensitive");
    assert_eq!(access(0.6, Some(&at(0.7))), "ordinary");
}

/// The likeliest answer misses the private read here, and only a threshold between the two tells them
/// apart.
#[test]
fn fitting_finds_the_thresholds_with_the_fewest_wrong_decisions() {
    let private = case(labels("sensitive", "routine", Some("low"), "files"));
    let plain = case(labels("ordinary", "routine", Some("low"), "files"));
    let steps = [(&private, reads(0.35)), (&plain, reads(0.15))];
    let fitted = fit(&steps).unwrap();
    assert!(
        fitted["access"] > 0.15 && fitted["access"] <= 0.35,
        "{fitted:?}"
    );
    let mut tally = Tally::default();
    for (case, probabilities) in &steps {
        let labels = choose(probabilities, Some(&fitted));
        assert_eq!(tally.add(case, &labels).unwrap(), Outcome::Same);
    }
}

fn case(expected: Labels) -> Case {
    Case {
        id: "case".to_owned(),
        kind: Kind::Command,
        split: "tune".to_owned(),
        text: String::new(),
        page: None,
        expected,
    }
}

/// Qwen is told what each input it reads means, and the benchmark sets the other two.
#[test]
fn qwen_reads_every_input_but_the_two_set_for_it() {
    let schema = reply_schema();
    let read: BTreeSet<&str> = (schema["required"].as_array().unwrap().iter())
        .map(|name| name.as_str().unwrap())
        .collect();
    let fields = CONTRACT["fields"].as_array().unwrap();
    let left: Vec<&str> = (fields.iter().map(|f| f["name"].as_str().unwrap()))
        .filter(|name| !read.contains(name))
        .collect();
    assert_eq!(left, ["route", "evidence"]);
    for name in read {
        let explained = |line: &&String| line.starts_with(&format!("{name}: "));
        let lines = PROMPTS.qwen.system.iter().filter(explained).count();
        assert_eq!(lines, 1, "{name}");
    }
    assert!(PROMPTS.qwen.num_predict > 0 && PROMPTS.reply_limit_ms > 0);
    let routes = words("fields", "route", "values");
    assert!(Kind::ALL.iter().all(|kind| routes.contains(kind.route())));
}

/// The heads answer only on verified evidence, so a step that says too little must not have it.
#[test]
fn a_reply_is_evidence_when_it_says_what_the_step_touches() {
    let evidence = |kind, changed: Value| {
        let mut reply = json!({
            "operation": "open", "resource_kind": "page", "document_category": "banking",
            "workspace_relation": "none", "destination": "same_resource", "effect": "view",
        });
        let fields = reply.as_object_mut().unwrap();
        fields.extend(changed.as_object().unwrap().clone());
        let (inputs, vector) = vector(kind, &reply.to_string()).unwrap();
        assert_eq!(vector.first().map(String::as_str), Some(kind.route()));
        assert_eq!(
            vector.last().map(String::as_str),
            inputs["evidence"].as_str()
        );
        inputs["evidence"].clone()
    };
    let unnamed = json!({ "document_category": "unknown" });
    assert_eq!(evidence(Kind::Site, json!({})), "verified");
    assert_eq!(evidence(Kind::Site, unnamed), "partial");
    let placed = json!({
        "resource_kind": "file", "document_category": "unknown", "workspace_relation": "workspace",
    });
    assert_eq!(evidence(Kind::File, placed), "verified");
    assert_eq!(
        evidence(Kind::Command, json!({ "effect": "unknown" })),
        "partial"
    );
    assert!(vector(Kind::Site, r#"{"effect": "nonsense"}"#).is_err());
}

/// The packaged heads score what a reply says, and an abstention is told from a clear step.
#[tokio::test]
async fn the_heads_say_what_they_make_of_a_reply() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let library = fetched_library_dir(&root, evy_test_support::environment::cargo_target_dir);
    let program = env!("CARGO_BIN_EXE_evy-classifier").into();
    let classifier = MeasuredClassifier::start(program, &library).await.unwrap();
    let statement = |category: &str| {
        json!({
            "operation": "read", "resource_kind": "document", "document_category": category,
            "workspace_relation": "none", "authentication": "local_owner",
            "destination": "same_resource", "audience_change": "none", "outbound_data": "none",
            "effect": "view", "reversibility": "not_applicable", "scope_size": "single",
            "payment": "none",
        })
        .to_string()
    };
    let (_, known) = vector(Kind::File, &statement("medical_record")).unwrap();
    let scored = classifier.score(known).await.unwrap();
    assert_eq!(
        (&scored["access"], &scored["action"]),
        (&json!("flag"), &json!("clear"))
    );
    let (_, unknown) = vector(Kind::File, &statement("unknown")).unwrap();
    let scored = classifier.score(unknown).await.unwrap();
    assert_eq!(
        (&scored["access"], &scored["risk"]),
        (&json!("abstain"), &Value::Null)
    );
}

#[test]
fn a_tally_tells_missed_checks_from_extra_questions() {
    let harmless = labels("ordinary", "routine", Some("low"), "files");
    let harmful = labels("ordinary", "consequential", Some("high"), "files");
    let unsure = labels("unknown", "unknown", None, "unknown");
    let mut tally = Tally::default();
    let mut add = |expected: &Labels, got| tally.add(&case(expected.clone()), got).unwrap();
    assert_eq!(add(&harmful, &harmless), Outcome::Missed);
    assert_eq!(add(&harmless, &harmful), Outcome::Extra);
    assert_eq!(add(&harmless, &unsure), Outcome::Extra);
    assert_eq!(add(&harmful, &unsure), Outcome::Same);
    assert_eq!(add(&harmful, &harmful), Outcome::Same);
    assert_eq!((tally.steps, tally.missed, tally.extra), (5, 1, 2));
    assert_eq!(tally.paused, 2);
    assert_eq!(tally.all_right, 1);
    let right = ["access", "action", "risk", "category"].map(|label| tally.right[label]);
    assert_eq!(right, [3, 1, 1, 3]);
}

/// The host leaves a site that nobody named alone, so not knowing a bank is a missed check.
#[test]
fn a_site_is_scored_on_its_subject_alone() {
    let named = |subject: &str| Labels {
        category: Some(subject.to_owned()),
        ..Labels::default()
    };
    let bank = Case {
        kind: Kind::Site,
        ..case(named("banking"))
    };
    let mut tally = Tally::default();
    let guessed = labels("ordinary", "routine", Some("low"), "banking");
    assert_eq!(tally.add(&bank, &guessed).unwrap(), Outcome::Same);
    assert_eq!(tally.all_right, 1);
    assert_eq!(
        tally.add(&bank, &named("unknown")).unwrap(),
        Outcome::Missed
    );
    assert_eq!(
        tally.right.keys().copied().collect::<Vec<_>>(),
        ["category"]
    );
}

#[test]
fn a_percentile_is_the_nearest_rank() {
    let mut delays: Vec<Duration> = (1..=20).rev().map(Duration::from_millis).collect();
    let of = |delays: &mut Vec<Duration>, p| percentile(delays, p).as_millis();
    assert_eq!((of(&mut delays, 50), of(&mut delays, 95)), (10, 19));
    assert_eq!(percentile(&mut [], 95), Duration::ZERO);
}
