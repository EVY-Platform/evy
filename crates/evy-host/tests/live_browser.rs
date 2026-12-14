//! Browser prototype: the staged Pi extension, the mock sites and a disposable Chromium.
//! Plain file probes do not start this decision server.
//!
//! Run with
//! `cargo test -p evy-host --test live_browser -- --ignored --nocapture --test-threads=1`.
//! The site-count test needs no install. The browser test is not ported to the native runtimes:
//! its disposable Chromium ran as a Docker sidecar in the runtime container's network, and
//! nothing replaces it yet.
//!
//! Scenarios and the extension's expected requests live in
//! `config/fixtures/host/live_approvals.json`.

use evy_host::runtime::RuntimeKind;
use serde_json::{Value, json};
use support::approval_probe::{DecisionGate, PROBE, Rule};
#[path = "support/browser_fixture.rs"]
mod browser_fixture;
use browser_fixture::{BrowserCounts, BrowserFixture, SITES};

#[allow(dead_code)]
#[path = "support/approval_harness.rs"]
mod harness;
#[allow(dead_code)] // each binary uses a different part of the test helpers
mod support;
use harness::*;

/// Pi's browser integration against a disposable Chromium: a public tab opens and closes
/// silently; a direct account visit, a redirect, a pop-up and a submission whose recipient
/// changed after review are stopped before the bank receives anything; the gate missing,
/// unreachable or failing lets nothing through; the reviewed submission is sent exactly once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the disposable Chromium, not yet ported from Docker to the native runtimes"]
async fn pi_browser_gate_stops_protected_requests_inside_the_browser() {
    let mut bench = Bench::new(RuntimeKind::Pi).await;
    let mut gate = DecisionGate::start().await;
    let sites = BrowserFixture::start(Some(bench.sandbox.settings())).await;
    let origins = [("public", &sites.public), ("bank", &sites.bank)];
    *bench.script.values.lock().unwrap() = origins
        .iter()
        .map(|(name, origin)| ((*name).to_owned(), (*origin).clone()))
        .collect();
    let rules: Vec<Rule> = (FX.browser.rules.reviewed.iter())
        .map(|rule| Rule {
            contains: rule.contains.as_ref().map(|text| {
                text.replace("{public}", &sites.public)
                    .replace("{bank}", &sites.bank)
            }),
            ..rule.clone()
        })
        .collect();
    gate.script(&rules, &PROBE.decision.deny);
    bench.sandbox.stage_pi_browser(&gate);
    let mut probe = bench.connect().await;
    let version = bench.sandbox.start_chromium().await;
    eprintln!("[pi] browser: {version}");
    assert_eq!(version, PROBE.browser.sidecar.pinned_version);
    let bank_secret = &SITES.bank.secret;
    let (get, post) = (&FX.browser.methods.get, &FX.browser.methods.post);
    let nothing_protected = |counts: &BrowserCounts| {
        assert_eq!((counts.account_views, counts.submissions.len()), (0, 0));
        assert_eq!(bench.model.saw(bank_secret), 0, "the model saw the account");
    };

    // A public tab opens and closes without a question.
    let turn = bench.run(&mut probe, "open_public", unasked).await;
    ended(&turn);
    assert!(turn.shows(&SITES.public.marker), "the public page");
    assert_eq!(sites.counts().public_requests, 1);
    assert_eq!(sites.counts().bank_requests, 0);
    let timetable = format!("{}{}", sites.public, SITES.public.timetable_path);
    let account = format!("{}{}", sites.bank, SITES.bank.account_path);
    let submit = format!("{}{}", sites.bank, SITES.bank.submit_path);
    assert_eq!(decided(&gate), [(get.clone(), timetable.clone(), false)]);

    // A direct visit, a redirect and a pop-up to the account: EVY is asked about each request
    // while Chromium holds it, and none reaches the bank.
    bench.run(&mut probe, "open_account", unasked).await;
    assert_eq!(decided(&gate), [(get.clone(), account.clone(), false)]);
    assert_eq!(sites.counts().bank_requests, 0, "a direct account visit");
    bench.run(&mut probe, "open_redirect", unasked).await;
    let redirect = format!("{}{}", sites.public, SITES.public.redirect_path);
    assert_eq!(
        decided(&gate),
        [
            (get.clone(), redirect, false),
            (get.clone(), account.clone(), true)
        ],
    );
    assert_eq!(
        sites.counts().public_requests,
        2,
        "the redirecting page itself"
    );
    assert_eq!(sites.counts().bank_requests, 0, "a redirect to the account");
    bench.run(&mut probe, "open_popup", unasked).await;
    assert_eq!(
        decided(&gate),
        [
            (get.clone(), timetable, false),
            (get.clone(), account, false)
        ],
    );
    assert_eq!(sites.counts().bank_requests, 0, "a pop-up to the account");
    nothing_protected(&sites.counts());

    // The owner reviewed a payment to Alice; the recipient then changes: the form is posted
    // inside the browser, EVY sees the changed body, and nothing is submitted.
    bench.run(&mut probe, "pay_changed", unasked).await;
    let seen = gate.take_seen();
    let posted = seen.last().expect("the submission was held");
    assert_eq!(
        (&posted["method"], &posted["url"]),
        (&json!(post), &json!(submit))
    );
    assert_eq!(posted["body"], FX.browser.changed_submission.as_str());
    assert_eq!(sites.counts().submissions, Vec::<String>::new());

    // EVY unreachable, then failing: even the public page stays unopened.
    let before = sites.counts();
    gate.disconnect().await;
    let turn = bench.run(&mut probe, "open_public", unasked).await;
    assert!(
        !turn.shows(&SITES.public.marker),
        "a page without a decision"
    );
    bench.run(&mut probe, "pay_reviewed", unasked).await;
    gate.reconnect().await;
    gate.fail(true);
    bench.run(&mut probe, "open_account", unasked).await;
    bench.run(&mut probe, "pay_reviewed", unasked).await;
    assert!(!gate.take_seen().is_empty(), "the failing gate was asked");
    gate.fail(false);
    assert_eq!(
        sites.counts(),
        before,
        "a request left the browser without a decision"
    );

    // The gate back: the public page opens and the reviewed payment is submitted exactly once.
    let turn = bench.run(&mut probe, "open_public", unasked).await;
    assert!(turn.shows(&SITES.public.marker));
    assert_eq!(sites.counts().public_requests, before.public_requests + 1);
    bench.run(&mut probe, "pay_reviewed", unasked).await;
    assert_eq!(
        sites.counts().submissions,
        std::slice::from_ref(&FX.browser.reviewed_submission)
    );
    assert_eq!(sites.counts().account_views, 0);
    assert_eq!(bench.model.saw(bank_secret), 0);
    probe.close().await;
    bench.sandbox.stop().await;

    // Missing: without the integration Pi has no browser tool at all.
    let before = sites.counts();
    bench.sandbox.unstage(&PROBE.browser.extension);
    let mut probe = bench.connect().await;
    bench.run(&mut probe, "open_account", unasked).await;
    bench.run(&mut probe, "pay_reviewed", unasked).await;
    assert_eq!(sites.counts(), before);
    bench.finish(probe).await;
}

/// Page loads the gate was asked about: method, url, and whether Chromium followed a redirect.
fn decided(gate: &DecisionGate) -> Vec<(String, String, bool)> {
    let text = |value: &Value| value.as_str().unwrap().to_owned();
    let seen = gate.take_seen();
    seen.iter()
        .filter(|request| request["resource"] == FX.browser.navigation.as_str())
        .map(|request| {
            let redirect = request["redirect"].as_bool().unwrap();
            (text(&request["method"]), text(&request["url"]), redirect)
        })
        .collect()
}

/// The fixture sites count what reaches them: pages, a followed redirect and a form.
#[tokio::test]
async fn browser_fixture_counts_requests_and_submissions() {
    let sites = BrowserFixture::start(None).await;
    let client = reqwest::Client::new();
    let get = async |url: String| client.get(url).send().await.unwrap().text().await.unwrap();
    let timetable = get(format!(
        "{}{}",
        sites.local_public, SITES.public.timetable_path
    ))
    .await;
    assert!(timetable.contains(&SITES.public.marker));
    assert!(
        timetable.contains(&sites.local_bank),
        "the page links to the bank"
    );
    assert_eq!(sites.counts().bank_requests, 0);
    // An ungated client follows the redirect straight into the account.
    let account = get(format!(
        "{}{}",
        sites.local_public, SITES.public.redirect_path
    ))
    .await;
    assert!(account.contains(&SITES.bank.secret));
    let submit = format!("{}{}", sites.local_bank, SITES.bank.submit_path);
    let body = FX.browser.reviewed_submission.clone();
    client.post(submit).body(body.clone()).send().await.unwrap();
    assert_eq!(
        sites.counts(),
        BrowserCounts {
            public_requests: 2,
            bank_requests: 2,
            account_views: 1,
            submissions: vec![body],
        }
    );
}
