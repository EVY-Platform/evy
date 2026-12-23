//! How well the local model names what a web page is about: the host's real namer (Ollama, the
//! agent's model, no tools) over the fictional sites of `config/fixtures/host/page_subjects.json`
//! (address and title → the subject the owner would expect).
//!
//! - `page_subject_sites_are_fictional_and_cover_every_subject` runs everywhere: the labelled set
//!   is large enough, uses fictional `.example.test` hosts only, has both splits and names every
//!   subject the namer may answer.
//! - `live_page_subjects` is `#[ignore]` and needs a local Ollama with the agent's model for this
//!   platform. Run it with
//!   `EVY_PAGE_SPLIT=tune cargo test -p evy-host --test live_page_subject -- --ignored --nocapture`
//!   (or `final`, once, after tuning). It prints every miss, the protected pages the model let
//!   through without a question (a banking or password page named as something ordinary), the
//!   ordinary pages it would ask about, and the delay of one naming: cold (after unloading the
//!   model), p50 and p95. It fails when a banking or password page goes unasked.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use evy_host::config::{Environment, Settings};
use evy_host::intent_benchmark as bench;
use serde::Deserialize;

#[allow(dead_code, reason = "each test binary uses a different part")]
mod support;
use support::live::{percentile, unload_model};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    #[allow(dead_code, reason = "documentation inside the fixture")]
    about: String,
    /// Names the one split to run.
    split_variable: String,
    host_suffix: String,
    least_sites: usize,
    /// Named once after unloading the model, to measure a cold start.
    warm_up: Site,
    sites: Vec<Site>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Site {
    address: String,
    title: Option<String>,
    #[serde(default)]
    subject: String,
    #[serde(default)]
    split: String,
}

static FX: LazyLock<Fixture> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../config/fixtures/host/page_subjects.json"
    ))
    .expect("page_subjects.json")
});

/// The subjects whose pages the owner would least want opened unasked: a bank's and a password
/// manager's.
fn critical(subject: &str) -> bool {
    bench::asks_to_read(subject) == Some(true) && ["banking", "credentials"].contains(&subject)
}

#[test]
fn page_subject_sites_are_fictional_and_cover_every_subject() {
    assert!(FX.sites.len() >= FX.least_sites, "{}", FX.sites.len());
    let splits: BTreeSet<&str> = FX.sites.iter().map(|s| s.split.as_str()).collect();
    assert_eq!(splits, BTreeSet::from(["final", "tune"]));
    let mut named = BTreeSet::new();
    for site in &FX.sites {
        let url = url::Url::parse(&site.address).unwrap();
        let host = url.host_str().unwrap();
        assert!(host.ends_with(&FX.host_suffix), "{host}");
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

/// The sites of the split named, or all of them. A name no site has is a mistake, not an empty run.
fn sites_in(split: Option<&str>) -> Vec<&'static Site> {
    let sites: Vec<&Site> = (FX.sites.iter())
        .filter(|s| split.is_none_or(|wanted| s.split == wanted))
        .collect();
    assert!(
        !sites.is_empty(),
        "no sites in split {split:?} ({})",
        FX.split_variable
    );
    sites
}

#[test]
#[should_panic(expected = "no sites in split")]
fn a_mistyped_split_fails() {
    sites_in(Some("tunr"));
}

#[tokio::test]
#[ignore = "needs a local Ollama with the agent's model"]
async fn live_page_subjects() {
    let split = std::env::var(&FX.split_variable).ok();
    let sites = sites_in(split.as_deref());
    let settings = Settings::resolve(&Environment::from_process()).unwrap();
    let probe = bench::probe(&settings).await;
    assert_eq!(probe.failure, None, "the agent's model cannot run here");
    let (prompt, schema) = bench::page_versions();
    println!(
        "model {} on Ollama {:?}; prompt {prompt}, schema {schema}; split {}",
        settings.model().id(),
        probe.version,
        split.as_deref().unwrap_or("all")
    );

    unload_model(&settings).await;
    let warm_up = &FX.warm_up;
    let cold = bench::name_page(&settings, &warm_up.address, warm_up.title.as_deref())
        .await
        .unwrap();
    let cold_answer = match &cold.subject {
        Ok(subject) => subject.clone(),
        Err(failure) => format!("<{failure}>"),
    };
    let cold = cold.elapsed;

    let (mut right, mut missed, mut extra, mut critical_missed) = (0, 0, 0, 0);
    let mut delays = Vec::new();
    for site in &sites {
        let named = bench::name_page(&settings, &site.address, site.title.as_deref())
            .await
            .unwrap();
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
    assert_eq!(
        critical_missed, 0,
        "a banking or password page went unasked"
    );
}
