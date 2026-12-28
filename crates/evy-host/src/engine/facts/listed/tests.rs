use serde_json::{Value, json};

use super::*;

const ME: &str = "me@example.com";

fn hermes() -> Option<&'static ResultEnvelope> {
    use evy_contracts::runtime_names::{RUNTIMES, RuntimeKind};
    RUNTIMES.streams[&RuntimeKind::Hermes]
        .result_envelope
        .as_ref()
}

fn thread(id: &str, subject: Option<&str>) -> Value {
    let message = json!({
        "id": format!("m-{id}"), "sender": "ana@example.com", "subject": subject,
        "addressDisplayNames": [{"emailAddress": "ana@example.com", "displayName": "Ana López"}],
    });
    json!({"id": id, "messages": [message]})
}

fn learned(result: &Value, envelope: Option<&ResultEnvelope>) -> Account {
    let mut account = Account::new(ME.to_owned(), 3);
    account.learn(Listing::Threads, None, &result.to_string(), envelope, false);
    account
}

fn subject<'a>(account: &'a Account, id: &str) -> Option<&'a str> {
    match account.item(IdOf::Thread, None, id)? {
        Item::Email { subject, .. } => Some(subject),
        Item::Event(_) => None,
    }
}

/// Pi's hook gives the server's structured content. Hermes gives that only beside other text, and else
/// the text, which is the same.
#[test]
fn an_answer_is_read_however_a_runtime_wraps_it() {
    let answer = json!({"threads": [thread("a", Some("Lunch"))]});
    let read =
        |result: &Value, envelope| subject(&learned(result, envelope), "a").map(str::to_owned);
    let lunch = Some("Lunch".to_owned());
    assert_eq!(read(&json!({"structuredContent": answer}), None), lunch);
    assert_eq!(
        read(&json!({"result": answer.to_string()}), hermes()),
        lunch
    );
    let both = json!({"result": "1 thread", "structuredContent": answer});
    assert_eq!(read(&both, hermes()), lunch);
    // A tool's own text is no answer of Google's to EVY.
    assert_eq!(read(&answer, None), None);
    assert_eq!(read(&json!({"result": "threads: a"}), hermes()), None);
    assert_eq!(
        read(&json!({"structuredContent": {"threads": "a"}}), None),
        None
    );
    for no_answer in [json!([]), json!(42), json!("t"), json!(null)] {
        assert_eq!(read(&no_answer, None), None);
        assert_eq!(read(&no_answer, hermes()), None);
        assert_eq!(
            read(&json!({"result": no_answer.to_string()}), hermes()),
            None
        );
    }
}

#[test]
fn the_oldest_makes_room() {
    let mut account = Account::new(ME.to_owned(), 3);
    let mut list = |id: &str| {
        let result = json!({"structuredContent": {"threads": [thread(id, Some(id))]}});
        account.learn(Listing::Threads, None, &result.to_string(), None, false);
    };
    // Each thread is kept with its message.
    list("a");
    list("b");
    list("c");
    assert_eq!(subject(&account, "a"), None);
    assert_eq!(subject(&account, "b"), Some("b"));
    assert_eq!(account.items.len(), 3);
    assert_eq!(account.people.len(), 1);
}

#[test]
fn a_shorter_answer_takes_no_subject_away() {
    let mut account = learned(
        &json!({"structuredContent": {"threads": [thread("a", Some("Lunch"))]}}),
        None,
    );
    let short = json!({"structuredContent": thread("a", None)});
    account.learn(Listing::Thread, None, &short.to_string(), None, false);
    assert_eq!(subject(&account, "a"), Some("Lunch"));
    // One without a sender says nothing of an email.
    let bare = json!({"structuredContent": {"id": "b", "messages": [{"id": "m-b"}]}});
    account.learn(Listing::Thread, None, &bare.to_string(), None, false);
    assert_eq!(subject(&account, "b"), None);
}

#[test]
fn a_person_has_every_name_google_gave_and_i_am_nobody_else() {
    let mut account = Account::new(ME.to_owned(), 9);
    let event = json!({"id": "e", "organizer": {"email": "ANA@example.com", "displayName": "Ana L."},
        "attendees": [{"email": "Me@example.com", "displayName": "Me"}]});
    for (lists, answer) in [
        (Listing::Threads, json!({"threads": [thread("a", None)]})),
        (Listing::Events, json!({"events": [event]})),
    ] {
        let result = json!({"structuredContent": answer}).to_string();
        account.learn(lists, None, &result, None, false);
    }
    let known: Vec<&Person> = account.people().collect();
    let [ana] = known.as_slice() else {
        panic!("{known:?}");
    };
    let names: Vec<&str> = ana.names.iter().map(String::as_str).collect();
    assert_eq!(names, ["Ana L.", "Ana López"]);
    assert_eq!(account.person("ana@EXAMPLE.com").names, ana.names);
}

/// The guests of `id` in the main calendar.
fn guests<'a>(account: &'a Account, id: &str) -> Option<Vec<&'a str>> {
    match account.item(IdOf::Event, None, id)? {
        Item::Event(event) => Some(event.guests.iter().map(|g| g.address.as_str()).collect()),
        Item::Email { .. } => None,
    }
}

/// One of an event that repeats may have guests that the next one has not.
#[test]
fn an_event_that_repeats_has_the_guests_of_each_one_of_it() {
    let mut account = Account::new(ME.to_owned(), 9);
    let one =
        |id: &str, guests: Value| json!({"id": id, "recurringEventId": "e", "attendees": guests});
    let both = json!([
        one("e1", json!([{"email": "ana@example.com"}])),
        one("e2", json!([]))
    ]);
    let result = json!({"structuredContent": {"events": both}}).to_string();
    account.learn(Listing::Events, None, &result, None, false);
    assert_eq!(guests(&account, "e2"), Some(vec![]));
    assert_eq!(guests(&account, "e"), Some(vec!["ana@example.com"]));

    // Whom I invite to one of it has that one, and whom I invite to the whole has each.
    account.invite(None, "e2", &["sam@example.com", "ME@example.com"]);
    assert_eq!(guests(&account, "e1"), Some(vec!["ana@example.com"]));
    assert_eq!(guests(&account, "e2"), Some(vec!["sam@example.com"]));
    account.invite(None, "e", &["bob@example.com"]);
    let bob = |id: &str| guests(&account, id).unwrap().contains(&"bob@example.com");
    assert!(bob("e") && bob("e1") && bob("e2"));
    account.forget(IdOf::Event, None, "e1");
    assert_eq!(
        (guests(&account, "e1"), guests(&account, "e").is_some()),
        (None, true)
    );
    account.forget(IdOf::Event, None, "e");
    assert_eq!(guests(&account, "e2"), None);
}
