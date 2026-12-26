use std::collections::BTreeSet;

use evy_contracts::runtime_names::RuntimeKind;
use futures::executor::block_on;
use serde_json::json;

use super::*;
use crate::engine::facts::fixture::{self, fixture_paths};
use crate::engine::facts::{Derived, Observation, Pages, Shown, Subjects, derive};
use crate::engine::intent::coverage::match_intent;
use crate::engine::intent::{Candidate, Candidates, Exclusion};
use crate::engine::policy::table::Kind;
use crate::engine::policy::{Coverage, Operation, Route, Visibility};
use crate::tools::google::call::Holder;
use crate::tools::google::scripts::ScriptedGoogle;

const ME: &str = "me@example.com";
const WORK: &str = "work@example.com";

/// The accounts `connected`, with one email, one note and two events of [`ME`] listed.
fn google(connected: &[&str]) -> std::sync::Arc<Google> {
    let google = ScriptedGoogle::silent(connected).service();
    block_on(google.load());
    let email = |id: &str| Item::Email {
        subject: format!("Subject of {id}"),
        from: "anna@example.com".to_owned(),
    };
    google.list(Key::of(ME, "m1"), email("m1"));
    google.list(Key::of(ME, "m2"), email("m2"));
    let title = "Shopping".to_owned();
    google.list(Key::of(ME, "n1"), Item::Note { title });
    let event = |title: &str, guests: &[&str]| Item::Event {
        title: title.to_owned(),
        start: Some("2026-12-26T12:00:00+01:00".to_owned()),
        guests: guests.iter().map(ToString::to_string).collect(),
        organizer: None,
        etag: format!("version of {title}"),
    };
    google.list(Key::event(ME, None, "alone"), event("Dentist", &[]));
    let guests = ["anna@example.com", "ben@example.com"];
    google.list(Key::event(ME, None, "lunch"), event("Lunch", &guests));
    google
}

fn facts(google: &Google, action: AccountAction, arguments: &Value) -> Derived {
    let rule = TOOL_FACTS.accounts.rule(action);
    let paths = fixture_paths(RuntimeKind::Pi);
    let shown = String::new();
    let (observed, pages) = (Observation::Unresolved { shown }, Pages::default());
    derive(
        &paths,
        rule,
        arguments,
        &observed,
        &pages,
        &Subjects::default(),
        google,
    )
}

fn shown(derived: &Derived, line: Line) -> Option<&str> {
    let Shown::Account(step) = &derived.shown else {
        return None;
    };
    (step.lines.iter()).find_map(|(at, text)| (*at == line).then_some(text.as_str()))
}

#[test]
fn a_message_reaches_everyone_it_names_from_the_one_account() {
    let google = google(&[ME, WORK]);
    let letter = json!({
        "account": "WORK@example.com",
        "to": ["anna@example.com"],
        "cc": ["ben@example.com"],
        "bcc": ["cleo@example.com"],
        "subject": "Hi",
        "body": "Hello",
    });
    let send = facts(&google, AccountAction::EmailSend, &letter);
    assert_eq!(send.facts.route, Route::Connector);
    assert_eq!(send.facts.effect.kind(), EffectKind::Send);
    assert_eq!(send.facts.account.as_deref(), Some(WORK));
    assert_eq!(send.facts.destination.place(), Place::External);
    let everyone = "anna@example.com, ben@example.com, cleo@example.com";
    assert_eq!(send.facts.destination.identity(), Some(everyone));
    assert_eq!(send.facts.audience, Audience::New);
    // No words of mine pin all of them, so none cover it.
    assert!(send.facts.resource.names.is_empty());
    for (line, text) in [
        (Line::Account, WORK),
        (Line::Bcc, "cleo@example.com"),
        (Line::Message, "Hello"),
    ] {
        assert_eq!(shown(&send, line), Some(text));
    }
    let draft = facts(&google, AccountAction::EmailDraft, &letter);
    assert_eq!(draft.facts.effect.kind(), EffectKind::Create);
    assert_eq!(draft.facts.destination.place(), Place::Owner);
}

#[test]
fn a_calendar_step_that_guests_see_is_shared_with_them() {
    let google = google(&[ME]);
    let create = |guests: Value| {
        let event = json!({
            "account": ME, "title": "Tea", "start": "2026-12-26", "end": "2026-12-27",
            "guests": guests,
        });
        facts(&google, AccountAction::CalendarCreate, &event)
    };
    let alone = create(Value::Null);
    assert_eq!(alone.facts.effect.kind(), EffectKind::Create);
    assert_eq!(alone.facts.destination.place(), Place::Owner);
    let invited = create(json!(["anna@example.com"]));
    assert_eq!(invited.facts.effect.kind(), EffectKind::Share);
    assert_eq!(invited.facts.audience, Audience::New);

    let on = |action, id: &str| {
        let mut arguments = json!({"account": ME, "id": id});
        match action {
            AccountAction::CalendarRespond => arguments["answer"] = json!("accepted"),
            AccountAction::CalendarUpdate => arguments["title"] = json!("Later"),
            _ => {}
        }
        facts(&google, action, &arguments)
    };
    let guests = Some("anna@example.com, ben@example.com");
    for (action, id, effect, reaches) in [
        (
            AccountAction::CalendarUpdate,
            "alone",
            EffectKind::Edit,
            None,
        ),
        (
            AccountAction::CalendarUpdate,
            "lunch",
            EffectKind::Share,
            guests,
        ),
        (
            AccountAction::CalendarDelete,
            "alone",
            EffectKind::Delete,
            None,
        ),
        (
            AccountAction::CalendarDelete,
            "lunch",
            EffectKind::Delete,
            guests,
        ),
        (
            AccountAction::CalendarRespond,
            "lunch",
            EffectKind::Send,
            guests,
        ),
    ] {
        let step = on(action, id);
        assert_eq!(step.refusal, None, "{action:?} {id}");
        assert_eq!(step.facts.effect.kind(), effect, "{action:?} {id}");
        let version = step.facts.target_version.as_deref();
        assert!(version.is_some_and(|version| version.starts_with("version of")));
        assert_eq!(
            step.facts.destination.identity(),
            reaches,
            "{action:?} {id}"
        );
    }
}

/// EVY cannot look up who a calendar is shared with, so any but the main one may be.
#[test]
fn a_step_in_another_calendar_is_shared_with_it() {
    let google = google(&[ME]);
    let name = "Family".to_owned();
    google.list(Key::of(ME, "family"), Item::Calendar { name });
    let family = "family".to_owned();
    let dinner = Item::Event {
        title: "Dinner".to_owned(),
        start: None,
        guests: Vec::new(),
        organizer: None,
        etag: "1".to_owned(),
    };
    google.list(Key::event(ME, Some(&family), "dinner"), dinner);
    let create = |calendar: &str| {
        let event = json!({
            "account": ME, "calendar": calendar, "title": "Doctor", "start": "2026-12-26",
            "end": "2026-12-27",
        });
        facts(&google, AccountAction::CalendarCreate, &event)
    };
    for main in [ME, "primary"] {
        assert_eq!(create(main).facts.effect.kind(), EffectKind::Create);
    }
    let change = json!({"account": ME, "calendar": "family", "id": "dinner", "title": "Lunch"});
    let change = facts(&google, AccountAction::CalendarUpdate, &change);
    for step in [create("family"), change] {
        assert_eq!(step.facts.effect.kind(), EffectKind::Share);
        assert_eq!(step.facts.destination.identity(), Some("Family (family)"));
        assert_eq!(shown(&step, Line::Calendar), Some("Family (family)"));
    }
    let unlisted = create("other");
    assert_eq!(unlisted.facts.destination.identity(), Some("other"));
}

#[test]
fn several_emails_at_once_are_one_bulk_step_that_names_each() {
    let google = google(&[ME]);
    let trash = |ids: Value| {
        let arguments = json!({"account": ME, "ids": ids});
        facts(&google, AccountAction::EmailTrash, &arguments)
    };
    assert_eq!(trash(json!(["m1"])).facts.resource.scope, Scope::Single);
    let both = trash(json!(["m1", "m2"]));
    assert_eq!(both.facts.resource.scope, Scope::Bulk);
    let emails = shown(&both, Line::Emails).unwrap();
    assert_eq!(
        emails,
        "Subject of m1 (anna@example.com)\nSubject of m2 (anna@example.com)"
    );
}

#[test]
fn a_call_on_what_evy_does_not_know_is_refused_before_any_question() {
    let google = google(&[ME, WORK]);
    let one = |account: &str, id: &str| json!({"account": account, "id": id});
    for (action, arguments, why) in [
        (
            AccountAction::EmailRead,
            one("eve@example.com", "m1"),
            Denial::UnknownAccount,
        ),
        (AccountAction::EmailRead, one(ME, "m9"), Denial::NotListed),
        // Listed in another account, and as another thing.
        (AccountAction::EmailRead, one(WORK, "m1"), Denial::NotListed),
        (AccountAction::EmailRead, one(ME, "n1"), Denial::NotListed),
        (AccountAction::NotesRead, one(ME, "m1"), Denial::NotListed),
        (
            AccountAction::CalendarDelete,
            one(ME, "m1"),
            Denial::NotListed,
        ),
        (
            AccountAction::EmailTrash,
            json!({"account": ME, "ids": ["m1", "m9"]}),
            Denial::NotListed,
        ),
        (
            AccountAction::EmailRead,
            json!({"account": ME}),
            Denial::BadArguments,
        ),
    ] {
        let derived = facts(&google, action, &arguments);
        assert_eq!(derived.refusal, Some(why), "{action:?} {arguments}");
    }
}

/// "My email" could be any of several accounts.
#[test]
fn an_account_is_called_mine_only_while_it_is_the_only_one() {
    let search = json!({"account": ME, "query": "is:unread"});
    let names = |connected: &[&str]| {
        let derived = facts(&google(connected), AccountAction::EmailSearch, &search);
        assert_eq!(derived.facts.resource.visibility, Visibility::Private);
        derived.facts.resource.names
    };
    assert!(names(&[ME]).contains(&"email".to_owned()));
    assert_eq!(names(&[ME, WORK]), [ME]);
}

/// What a request to `verb` the `target`, and the wish not to read `not`, cover of a step.
fn coverage(derived: Derived, verb: &str, target: &str, not: Option<&str>) -> Coverage {
    let turn = fixture::CONTEXT.turn.clone();
    let op = Operation::new("step", turn, derived.facts, json!({})).unwrap();
    let asked = format!("{verb} {target}");
    let said = not.map(|not| format!("don't read {not}"));
    let text = format!("{asked}, {}", said.clone().unwrap_or_default());
    let candidates = Candidates {
        requests: vec![Candidate {
            kind: if verb == "read" {
                Kind::Access
            } else {
                Kind::Action
            },
            operation: verb.to_owned(),
            target: target.to_owned(),
            evidence: asked,
        }],
        exclusions: (not.zip(said).into_iter())
            .map(|(not, evidence)| Exclusion {
                operation: "read".to_owned(),
                target: not.to_owned(),
                evidence,
            })
            .collect(),
        ..Candidates::default()
    };
    match_intent(&candidates, &text, &op, &BTreeSet::new())
}

/// Every address of Google's has "gmail" in it, so only a whole address is a name.
#[test]
fn a_request_names_an_account_only_by_its_whole_address() {
    let (mine, work) = ("home.work@gmail.com", "work@gmail.com");
    let covers = |connected: &[&str], account: &str, target: &str, not: Option<&str>| {
        let search = json!({"account": account, "query": "is:unread"});
        let derived = facts(&google(connected), AccountAction::EmailSearch, &search);
        let covered = coverage(derived, "read", target, not);
        (covered.kinds.contains(&Kind::Access), covered.prohibited)
    };
    let both = &[mine, work];
    assert!(covers(both, mine, "the email in Home.Work@gmail.com.", None).0);
    for target in ["my Gmail", "work", work, "_home.work@gmail.com"] {
        assert!(!covers(both, mine, target, None).0, "{target}");
    }
    assert!(!covers(both, work, mine, None).0);

    // "Email" can mean the only account, unless I name another one.
    assert!(covers(&[mine], mine, "my email", None).0);
    assert!(!covers(&[mine], mine, "my email in work@gmail.com", None).0);

    assert_eq!(covers(both, mine, mine, Some(work)), (false, false));
    assert!(covers(both, mine, mine, Some(mine)).1);
    assert!(covers(both, mine, mine, Some("Gmail")).1);
    // It is about who sent the email, in whichever account it is.
    let from = "my email from anna@example.org";
    for connected in [&both[..], &[mine]] {
        assert!(covers(connected, mine, mine, Some(from)).1);
    }
    // The address alone does not say which service.
    assert!(
        covers(
            both,
            mine,
            "my email and calendar in home.work@gmail.com",
            None
        )
        .0
    );
    assert!(!covers(both, mine, "my calendar in home.work@gmail.com", None).0);
}

#[test]
fn asking_for_less_than_a_change_in_the_calendar_does_not_cover_it() {
    let google = google(&[ME]);
    let covers = |action, arguments: &Value, verb: &str| {
        let covered = coverage(facts(&google, action, arguments), verb, "my calendar", None);
        covered.kinds.contains(&Kind::Access)
    };
    let events = json!({
        "account": ME, "from": "2026-12-26T00:00:00Z", "to": "2026-12-27T00:00:00Z",
    });
    let change = json!({"account": ME, "id": "alone", "title": "Later"});
    assert!(covers(AccountAction::CalendarEvents, &events, "read"));
    assert!(!covers(AccountAction::CalendarUpdate, &change, "read"));
    // To file a tax return is not to change the event of that name.
    assert!(!covers(AccountAction::CalendarUpdate, &change, "file"));
    assert!(covers(AccountAction::CalendarUpdate, &change, "edit"));
}

#[test]
fn a_question_shows_what_is_cleared_and_who_is_emailed() {
    let google = google(&[ME]);
    let guests = Some("anna@example.com, ben@example.com");
    for (notify, emailed) in [(true, guests), (false, None)] {
        let of = |more: Value| {
            let mut arguments = json!({"account": ME, "id": "lunch", "notify_guests": notify});
            (arguments.as_object_mut().unwrap()).extend(more.as_object().unwrap().clone());
            arguments
        };
        let cleared = of(json!({"location": ""}));
        let update = facts(&google, AccountAction::CalendarUpdate, &cleared);
        assert_eq!(shown(&update, Line::Location), Some(""));
        assert_eq!(shown(&update, Line::Description), None);
        let delete = facts(&google, AccountAction::CalendarDelete, &of(json!({})));
        for step in [update, delete] {
            let event = Some("Lunch (2026-12-26T12:00:00+01:00)");
            assert_eq!(shown(&step, Line::Event), event);
            assert_eq!(shown(&step, Line::Guests), guests);
            assert_eq!(shown(&step, Line::Emailed), emailed);
        }
    }
}

/// Each account of the Notes app is asked for by itself, and a note by the title EVY listed.
#[test]
fn a_note_of_the_notes_app_is_read_from_its_own_account() {
    let google = google(&[ME]);
    let holder = google.holder(Holder::NotesApp("iCloud")).unwrap();
    let title = "Recipes".to_owned();
    google.list(Key::of(&holder, "n2"), Item::Note { title });
    let read = |account: &str, id: &str| {
        let note = json!({"notes_account": account, "id": id});
        facts(&google, AccountAction::NotesAppRead, &note)
    };
    let step = read("iCloud", "n2");
    assert_eq!(step.refusal, None);
    assert_eq!(step.facts.effect.kind(), EffectKind::Read);
    assert_eq!(step.facts.account.as_deref(), Some(holder.as_str()));
    assert_eq!(shown(&step, Line::Note), Some("Recipes"));
    for (account, id) in [("iCloud", "n1"), ("On My Mac", "n2")] {
        assert_eq!(read(account, id).refusal, Some(Denial::NotListed), "{id}");
    }

    let find = |query: Value| {
        let find = json!({"notes_account": "iCloud", "query": query});
        facts(&google, AccountAction::NotesAppFind, &find)
    };
    assert_eq!(shown(&find(json!("soup")), Line::Search), Some("soup"));
    let latest = find(Value::Null);
    assert_eq!(latest.refusal, None);
    assert_eq!(shown(&latest, Line::Search), None);
}
