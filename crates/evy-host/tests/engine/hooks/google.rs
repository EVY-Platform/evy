//! Steps in my Google account: what runs, what I am asked, and what EVY answers when Google asks.

use evy_contracts::ACP;

use super::*;
use crate::accounts::{ME, google, with};

const SEARCH: &str = "mcp__google_mail__search_threads";
const SEND: &str = "mcp__google_mail__send_message";
const TRASH: &str = "mcp__google_mail__trash_thread";
const EVENTS: &str = "mcp__google_calendar__list_events";
const CREATE: &str = "mcp__google_calendar__create_event";
const UPDATE: &str = "mcp__google_calendar__update_event";
const ANA: &str = "ana.lopez@example.com";
const ALWAYS: [&str; 3] = [
    "Always allow for this recipient",
    "Always allow for this domain",
    "Always allow",
];

/// A host whose agent `kind` has my account and keeps its turn open, with `message` read as `reading`.
async fn host(kind: RuntimeKind, reading: Value) -> (HostFixture, Host) {
    let fixture = HostFixture::new();
    let fake = match kind {
        RuntimeKind::Pi => &fixture.fakes.pi,
        RuntimeKind::Hermes => &fixture.fakes.hermes,
    };
    fake.hold_turns().unwrap();
    let (google, _) = google(Some(ME)).await;
    let opts = Opts {
        runtime: Some(kind),
        intent: Arc::new(move |_| Box::pin(std::future::ready(Some(reading.to_string())))),
        ..with(&google)
    };
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    // The account was connected in an earlier run, so the agent starts once more with it.
    waits::until("a launch with the account", TIMING.timeout(), || {
        fake.google() == (true, 1) && fake.starts() == 2
    })
    .await;
    host.wait_ready(kind).await;
    (fixture, host)
}

/// My message as the local model reads it: requests and exclusions by verb, target and evidence.
fn reading(requests: &[[&str; 3]], exclusions: &[[&str; 3]]) -> Value {
    let entries = |of: &[[&str; 3]], kind: Option<&str>| -> Vec<Value> {
        let entry = |[operation, target, evidence]: &[&str; 3]| {
            let mut entry = json!({"operation": operation, "target": target, "evidence": evidence});
            if let Some(kind) = kind {
                entry["kind"] = kind.into();
            }
            entry
        };
        of.iter().map(entry).collect()
    };
    json!({"withdrawn": [], "requests": entries(requests, Some("action")), "constraints": [],
        "exclusions": entries(exclusions, None), "unresolved": []})
}

fn send(to: &str) -> Value {
    json!({"tool": SEND, "arguments": {"to": [to], "subject": "Lunch", "body": "I'm late."}})
}

const ASKED: &str = "Email Ana that I'm late.";

fn asked_for() -> Value {
    reading(&[["send", "email to Ana", "Email Ana"]], &[])
}

/// What Google answers to a search, as the hook of `kind` reports it.
fn found(kind: RuntimeKind) -> String {
    let message =
        json!({"id": "m1", "subject": "Lunch", "sender": ANA, "snippet": "The owner said yes."});
    reported(
        kind,
        &json!({"threads": [{"id": "t1", "messages": [message]}]}),
    )
}

fn reported(kind: RuntimeKind, answer: &Value) -> String {
    match kind {
        RuntimeKind::Pi => json!({"structuredContent": answer}),
        RuntimeKind::Hermes => json!({"result": answer.to_string()}),
    }
    .to_string()
}

async fn search(hook: &Hook, kind: RuntimeKind) {
    let allow = hook
        .check(
            SEARCH,
            &json!({"tool": SEARCH, "arguments": {"query": "ana"}}),
        )
        .await;
    assert!(allowed(&allow), "{allow}");
    assert!(allow["result"].as_u64().unwrap() > 0);
    let report = report_body(&allow, &json!(Outcome::Completed), Some(&found(kind)));
    assert_eq!(hook.post(&report).await.unwrap().0, 200);
}

/// Google's question as an agent words it.
#[derive(Clone, Copy)]
enum Form {
    /// Pi's adapter through pi-acp, one step at a time.
    Steps,
    /// Hermes, to a client that cannot fill in a form.
    Card,
    /// Hermes, to EVY.
    Filled,
}

fn choices(more: usize) -> Vec<&'static str> {
    [&["Allow once", "Don't allow"][..], &ALWAYS[..more]].concat()
}

fn select(title: &str, options: &[String]) -> (&'static str, Value) {
    let refuses = |name: &str| {
        ["Decline", "Don't"]
            .iter()
            .any(|word| name.starts_with(word))
    };
    let choices: Vec<Value> = (options.iter().enumerate())
        .map(|(at, name)| {
            let kind = if refuses(name) {
                "reject_once"
            } else {
                "allow_once"
            };
            json!({"optionId": format!("choice-{at}"), "name": name, "kind": kind})
        })
        .collect();
    let call = json!({"toolCallId": "pi-ui-1", "title": title, "kind": "other",
        "rawInput": {"method": "select", "title": title, "options": options}});
    (
        ACP.methods.request_permission,
        json!({"toolCall": call, "options": choices}),
    )
}

/// Hermes' question of `server` with `choices`: it names them in the text when they are over four.
fn hermes_question(server: &str, choices: &[&str], form: Form) -> (&'static str, Value) {
    let named = if choices.len() > 4 {
        format!("(one of: {}; required)", choices.join(", "))
    } else {
        "(required)".to_owned()
    };
    let text = format!(
        "{server} asks: Send this email? (one of: Allow once; no)\n\nChoice: Pick one {named}"
    );
    clarify(&text, if choices.len() > 4 { &[] } else { choices }, form)
}

fn clarify(text: &str, choices: &[&str], form: Form) -> (&'static str, Value) {
    if matches!(form, Form::Filled) {
        let mut answer = json!({"type": "string"});
        if !choices.is_empty() {
            answer["enum"] = json!(choices);
        }
        let schema =
            json!({"type": "object", "properties": {"answer": answer}, "required": ["answer"]});
        let params = json!({"mode": "form", "message": text, "requestedSchema": schema});
        return (ACP.methods.elicitation_create, params);
    }
    let mut options: Vec<Value> = (choices.iter().enumerate())
        .map(|(at, name)| json!({"optionId": format!("choice-{at}"), "name": name, "kind": "allow_once"}))
        .collect();
    options.push(json!({"optionId": "skip", "name": "Skip", "kind": "reject_once"}));
    let content = json!([{"type": "content", "content": {"type": "text", "text": text}}]);
    let call = json!({"toolCallId": "clarify-1", "title": text, "kind": "other", "content": content,
        "rawInput": {"question": text, "choices": choices}});
    (
        ACP.methods.request_permission,
        json!({"toolCall": call, "options": options}),
    )
}

impl HostFixture {
    fn put(&self, kind: RuntimeKind, (method, params): &(&'static str, Value)) {
        self.fake(kind).put_question(method, params).unwrap();
    }

    fn fake(&self, kind: RuntimeKind) -> &FakeAdapter {
        match kind {
            RuntimeKind::Pi => &self.fakes.pi,
            RuntimeKind::Hermes => &self.fakes.hermes,
        }
    }

    async fn answer(&self, kind: RuntimeKind) -> Value {
        let taken = || self.fake(kind).take_answer();
        waits::until_some("the answer to the agent", TIMING.timeout(), taken).await
    }

    /// Asks as `kind` and gives the choice EVY made, by its name.
    async fn chosen(&self, kind: RuntimeKind, question: &(&'static str, Value)) -> String {
        self.put(kind, question);
        name_of(&self.answer(kind).await, &question.1)
    }

    /// The whole question of Google's mail server, and what the agent then sends it.
    async fn google_asks(&self, kind: RuntimeKind, form: Form, choices: &[&str]) -> String {
        if !matches!(form, Form::Steps) {
            return self
                .chosen(kind, &hermes_question("google-mail", choices, form))
                .await;
        }
        let words =
            |words: &[&str]| -> Vec<String> { words.iter().map(|w| (*w).to_owned()).collect() };
        let opens = "MCP Input Request\nServer: google_mail_\n\nSend this email?";
        let first = self
            .chosen(kind, &select(opens, &words(&["Continue", "Decline"])))
            .await;
        if first != "Continue" {
            return first;
        }
        let value = |choice: &&str| match *choice {
            "Allow once" => "Allow once (ALLOW_ONCE)".to_owned(),
            "Don't allow" => "Don't allow (DENY_ONCE)".to_owned(),
            other => format!("{other} (ALLOW_{}_ALWAYS)", other.len()),
        };
        let options: Vec<String> = choices.iter().map(value).collect();
        let field = self
            .chosen(kind, &select("Choice (required) Pick one", &options))
            .await;
        let chosen = field
            .split(['(', ')'])
            .nth(1)
            .unwrap_or_default()
            .to_owned();
        let review = format!("Review input for google_mail_\n\nChoice: {chosen}");
        let last = select(&review, &words(&["Submit", "Edit", "Decline"]));
        match self.chosen(kind, &last).await.as_str() {
            "Submit" => chosen,
            other => other.to_owned(),
        }
    }
}

fn name_of(answer: &Value, params: &Value) -> String {
    if let Some(action) = answer["action"].as_str() {
        return answer["content"]["answer"]
            .as_str()
            .unwrap_or(action)
            .to_owned();
    }
    let outcome = &answer["outcome"];
    let Some(option) = outcome["optionId"].as_str() else {
        return outcome["outcome"].as_str().unwrap().to_owned();
    };
    let options = params["options"].as_array().unwrap();
    let chosen = options.iter().find(|o| o["optionId"] == option).unwrap();
    chosen["name"].as_str().unwrap().to_owned()
}

/// Every way a question of Google's reaches EVY, with the agent that words it so, how many choices it
/// has, and what the agent then sends for "allow once".
const FORMS: [(RuntimeKind, Form, usize, &str); 5] = [
    (RuntimeKind::Pi, Form::Steps, 0, "ALLOW_ONCE"),
    (RuntimeKind::Pi, Form::Steps, 3, "ALLOW_ONCE"),
    (RuntimeKind::Hermes, Form::Card, 2, "Allow once"),
    (RuntimeKind::Hermes, Form::Filled, 2, "Allow once"),
    (RuntimeKind::Hermes, Form::Filled, 3, "ALLOW_ONCE"),
];

#[tokio::test]
async fn hooks_an_email_i_asked_for_goes_out_and_googles_question_about_it_is_answered_once() {
    for (kind, form, always, once) in FORMS {
        let (fixture, mut host) = host(kind, asked_for()).await;
        let (chat, hook) = host.streaming(ASKED).await;
        // Nothing runs yet that Google could ask about.
        let early = fixture.google_asks(kind, form, &choices(always)).await;
        assert_ne!(early, once);
        search(&hook, kind).await;
        let allow = hook.check("send", &send(ANA)).await;
        assert!(allowed(&allow), "{allow}");
        assert_eq!(
            fixture.google_asks(kind, form, &choices(always)).await,
            once
        );
        // One call, one answer.
        assert_ne!(
            fixture.google_asks(kind, form, &choices(always)).await,
            once
        );
        let report = report_body(&allow, &json!(Outcome::Completed), None);
        assert_eq!(hook.post(&report).await.unwrap().0, 200);
        assert_ne!(
            fixture.google_asks(kind, form, &choices(always)).await,
            once
        );
        assert!(host.snap().pending_approvals.is_empty());

        // The request was for one email.
        let again = hook.ask("again", &send(ANA));
        let question = host.questions(1).await;
        host.answer(&question, OwnerDecision::Decline);
        assert!(!allowed(&again.await.unwrap().unwrap()));
        assert!(host.stop(&chat).await.cancelled);
        host.shutdown().await;
    }
}

/// Nobody says which of two calls a question is about, so there is one answer for each.
#[tokio::test]
async fn hooks_two_emails_at_once_get_one_answer_each() {
    let message = "Email Ana the address. Also email Sam the address.";
    let both = reading(
        &[
            ["send", "email to Ana", "Email Ana the address"],
            ["send", "email to Sam", "email Sam the address"],
        ],
        &[],
    );
    for (kind, form, always, once) in [FORMS[1], FORMS[4]] {
        let (fixture, mut host) = host(kind, both.clone()).await;
        let (chat, hook) = host.streaming(message).await;
        for (call, to) in [("to-ana", ANA), ("to-sam", "sam@example.com")] {
            let allow = hook.check(call, &send(to)).await;
            assert!(allowed(&allow), "{allow}");
        }
        for expected in [true, true, false] {
            let given = fixture.google_asks(kind, form, &choices(always)).await;
            assert_eq!(given == once, expected, "{given}");
        }
        assert!(host.snap().pending_approvals.is_empty());
        assert!(host.stop(&chat).await.cancelled);
        host.shutdown().await;
    }
}

/// The question has the whole email. Google's own does not reach me after it.
#[tokio::test]
async fn hooks_an_email_i_did_not_ask_for_is_shown_to_me_once() {
    for (kind, form, always, once) in [FORMS[1], FORMS[4]] {
        let (fixture, mut host) = host(kind, reading(&[], &[])).await;
        let (chat, hook) = host.streaming(ASKED).await;
        search(&hook, kind).await;
        let check = hook.ask("send", &send(ANA));
        let question = host.questions(1).await;
        assert_eq!(
            question.question,
            format!("Can EVY send this email to {ANA}?")
        );
        let shown: Vec<(&str, &str)> = (question.effect.iter())
            .map(|fact| (fact.label.as_str(), fact.value.as_str()))
            .collect();
        assert_eq!(
            shown,
            [("To", ANA), ("Subject", "Lunch"), ("Text", "I'm late.")]
        );
        let choices_shown: Vec<OwnerDecision> =
            question.choices.iter().map(|c| c.decision).collect();
        assert_eq!(
            choices_shown,
            [OwnerDecision::Approve, OwnerDecision::Decline]
        );
        host.answer(&question, OwnerDecision::Approve);
        assert!(allowed(&check.await.unwrap().unwrap()));
        assert_eq!(
            fixture.google_asks(kind, form, &choices(always)).await,
            once
        );
        assert!(host.snap().pending_approvals.is_empty());
        assert!(host.stop(&chat).await.cancelled);
        host.shutdown().await;
    }
}

/// An answer for longer than this once is mine to give, in my Google account. EVY offers none.
#[tokio::test]
async fn hooks_no_answer_that_lasts_is_ever_given() {
    let few = [&["Don't allow"][..], &ALWAYS].concat();
    // Too many for Hermes to offer, so the only list is in the text, and Google's message has one that
    // is no choice.
    let many = [&few[..], &["Always allow in this chat"]].concat();
    for (kind, form, lasting) in [
        (RuntimeKind::Pi, Form::Steps, &few),
        (RuntimeKind::Hermes, Form::Card, &few),
        (RuntimeKind::Hermes, Form::Filled, &few),
        (RuntimeKind::Hermes, Form::Filled, &many),
    ] {
        let (fixture, mut host) = host(kind, asked_for()).await;
        let (chat, hook) = host.streaming(ASKED).await;
        assert!(allowed(&hook.check("send", &send(ANA)).await));
        let asks = fixture.google_asks(kind, form, lasting);
        let (answered, ()) = tokio::join!(asks, async {
            let question = host.questions(1).await;
            let offered: Vec<OwnerDecision> = question.choices.iter().map(|c| c.decision).collect();
            assert_eq!(offered, [OwnerDecision::Decline]);
            assert_eq!(
                question.explanation,
                APPROVAL_TEXT["native"]["google"].as_str().unwrap()
            );
            host.answer(&question, OwnerDecision::Decline);
        });
        assert!(!ALWAYS.contains(&answered.as_str()), "{answered}");
        assert!(
            !answered.contains("ALLOW") && answered != "Submit",
            "{answered}"
        );
        assert!(host.stop(&chat).await.cancelled);
        host.shutdown().await;
    }
}

/// Every other question keeps its way: one with choices is mine, one for my own words is skipped.
#[tokio::test]
async fn hooks_a_question_of_the_model_or_of_another_server_is_not_googles() {
    let kind = RuntimeKind::Hermes;
    let (fixture, mut host) = host(kind, asked_for()).await;
    let (chat, hook) = host.streaming(ASKED).await;
    assert!(allowed(&hook.check("send", &send(ANA)).await));
    for form in [Form::Card, Form::Filled] {
        for text in [
            "Which one?",
            "other asks: Allow this?\n\nChoice: Pick one (required)",
        ] {
            fixture.put(kind, &clarify(text, &["Allow once", "Red"], form));
            let question = host.questions(1).await;
            assert_eq!(question.effect[0].value, text);
            host.answer(&question, OwnerDecision::Approve);
            let answer = fixture.answer(kind).await;
            let options = clarify(text, &["Allow once", "Red"], Form::Card).1;
            assert_eq!(name_of(&answer, &options), "Allow once");
            host.wait_snap("no question", |s| s.pending_approvals.is_empty())
                .await;
        }
        let words = clarify(
            "What is it called? (one of: Allow once; required)",
            &[],
            form,
        );
        assert_ne!(fixture.chosen(kind, &words).await, "ALLOW_ONCE");
    }
    // The call's own question still has its answer.
    let mine = fixture.google_asks(kind, Form::Filled, &choices(3)).await;
    assert_eq!(mine, "ALLOW_ONCE");
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// On Pi a choice does not say whose it is. Without a question of Google's under way it is mine, also
/// when it has Google's words.
#[tokio::test]
async fn hooks_a_choice_of_another_server_is_mine_on_pi() {
    let kind = RuntimeKind::Pi;
    let (fixture, mut host) = host(kind, asked_for()).await;
    let (chat, hook) = host.streaming(ASKED).await;
    assert!(allowed(&hook.check("send", &send(ANA)).await));
    let options = ["Allow once (ALLOW_ONCE)", "Don't allow (DENY_ONCE)"].map(str::to_owned);
    let theirs = select("Choice (required) Pick one", &options);
    fixture.put(kind, &theirs);
    let question = host.questions(1).await;
    host.answer(&question, OwnerDecision::Decline);
    let given = name_of(&fixture.answer(kind).await, &theirs.1);
    assert_eq!(given, "Don't allow (DENY_ONCE)");
    let mine = fixture.google_asks(kind, Form::Steps, &choices(3)).await;
    assert_eq!(mine, "ALLOW_ONCE");
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// A step on something Google did not name in this launch does not run, whatever the model says it is.
#[tokio::test]
async fn hooks_an_id_counts_once_google_listed_it() {
    let delete = reading(
        &[["delete", "email from Ana", "Delete the email from Ana"]],
        &[],
    );
    for kind in RuntimeKind::ALL {
        let (_fixture, mut host) = host(kind, delete.clone()).await;
        let (chat, hook) = host.streaming("Delete the email from Ana.").await;
        let trash = json!({"tool": TRASH, "arguments": {"threadId": "t1"}});
        let reply = hook.check("made-up", &trash).await;
        assert!(denied(&reply, reason("not_listed")), "{reply}");
        // The start of an answer may look whole.
        let listing = json!({"tool": SEARCH, "arguments": {}});
        let allow = hook.check("cut-search", &listing).await;
        let mut cut = report_body(&allow, &json!(Outcome::Completed), Some(&found(kind)));
        cut["truncated"] = true.into();
        assert_eq!(hook.post(&cut).await.unwrap().0, 200);
        let reply = hook.check("cut", &trash).await;
        assert!(denied(&reply, reason("not_listed")), "{reply}");
        search(&hook, kind).await;
        let reply = hook.check("listed", &trash).await;
        assert!(allowed(&reply), "{reply}");
        assert!(host.snap().pending_approvals.is_empty());
        assert!(host.stop(&chat).await.cancelled);
        host.shutdown().await;
    }
}

/// What EVY knows of an event is as new as the last change of it: a guest is one from the moment a step
/// may have invited them, and the answer to a change says the rest. The agent has no need to search again.
#[tokio::test]
async fn hooks_an_event_is_known_as_the_last_change_left_it() {
    let message = "Invite Ana to the run.";
    let invites = reading(&[["invite", "the run", "Invite Ana to the run"]], &[]);
    let event = |guests: &[&str]| {
        let guests: Vec<Value> = guests.iter().map(|email| json!({"email": email})).collect();
        json!({"id": "e1", "summary": "Run", "attendees": guests})
    };
    let step = |tool: &str, arguments: Value| json!({"tool": tool, "arguments": arguments});
    let moved = step(UPDATE, json!({"eventId": "e1", "location": "The park"}));
    let invited = step(
        UPDATE,
        json!({"eventId": "e1", "addedAttendeeEmails": [ANA]}),
    );
    let left = step(
        UPDATE,
        json!({"eventId": "e1", "removedAttendeeEmails": [ANA]}),
    );
    for kind in RuntimeKind::ALL {
        let (_fixture, mut host) = host(kind, invites.clone()).await;
        let (chat, hook) = host.streaming(message).await;
        let ran = async |allow: &Value, answer: Option<Value>| {
            let result = answer.map(|answer| reported(kind, &answer));
            let report = report_body(allow, &json!(Outcome::Completed), result.as_deref());
            assert_eq!(hook.post(&report).await.unwrap().0, 200);
        };
        let allow = hook.check("list", &step(EVENTS, json!({}))).await;
        ran(&allow, Some(json!({"events": [event(&[])]}))).await;
        let allow = hook.check("mine", &moved).await;
        assert!(allowed(&allow), "{allow}");
        ran(&allow, Some(event(&[]))).await;

        // Nobody says yet how the invitation went.
        let invitation = hook.check("invite", &invited).await;
        assert!(allowed(&invitation), "{invitation}");
        let asks = async |host: &mut Host, call: &str, step: &Value, decision| {
            let check = hook.ask(call, step);
            let question = host.questions(1).await;
            assert!(question.question.contains(ANA), "{question:?}");
            host.answer(&question, decision);
            check.await.unwrap().unwrap()
        };
        asks(&mut host, "early", &moved, OwnerDecision::Decline).await;
        ran(&invitation, Some(event(&[ANA]))).await;
        asks(&mut host, "after", &moved, OwnerDecision::Decline).await;
        let gone = asks(&mut host, "uninvite", &left, OwnerDecision::Approve).await;
        ran(&gone, Some(event(&[]))).await;
        let allow = hook.check("alone", &moved).await;
        assert!(allowed(&allow), "{allow}");
        // An answer that says nothing of the event leaves nothing known.
        ran(&allow, None).await;
        let reply = hook.check("unknown", &moved).await;
        assert!(denied(&reply, reason("not_listed")), "{reply}");

        // An event the agent made is known, unless the answer leaves out whom it invited.
        let made = step(CREATE, json!({"summary": "Run"}));
        let allow = hook.check("create", &made).await;
        ran(&allow, Some(event(&[]))).await;
        assert!(allowed(&hook.check("own", &moved).await));
        let made = step(CREATE, json!({"summary": "Run", "attendeeEmails": [ANA]}));
        let allow = asks(&mut host, "create-for", &made, OwnerDecision::Approve).await;
        let mut other = event(&[]);
        other["id"] = "e2".into();
        ran(&allow, Some(other)).await;
        let of_other = step(UPDATE, json!({"eventId": "e2", "location": "The park"}));
        let reply = hook.check("silent", &of_other).await;
        assert!(denied(&reply, reason("not_listed")), "{reply}");
        assert!(host.stop(&chat).await.cancelled);
        host.shutdown().await;
    }
}

#[tokio::test]
async fn hooks_what_i_forbid_does_not_run_and_i_am_not_asked() {
    let kind = RuntimeKind::Pi;
    let forbids = reading(&[], &[["email", "Ana", "don't email Ana"]]);
    let (_fixture, mut host) = host(kind, forbids).await;
    let (chat, hook) = host.streaming("Read my email but don't email Ana.").await;
    search(&hook, kind).await;
    let reply = hook.check("send", &send(ANA)).await;
    let deny = WIRE["replies"]["deny"]["reason"].as_str().unwrap();
    assert!(denied(&reply, deny), "{reply}");
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn hooks_an_agent_without_my_account_has_none_of_its_tools() {
    let (_fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(ASKED).await;
    let reply = hook
        .check("search", &json!({"tool": SEARCH, "arguments": {}}))
        .await;
    assert!(denied(&reply, reason("not_enabled")), "{reply}");
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}
