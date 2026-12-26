//! What EVY says and asks in a conversation: where it is kept, and what an answer to it does.

use evy_contracts::messages::{EvyMessage, MessageButton, MessageKind};
use evy_contracts::parts::REPAIR_TEXT;

use super::*;

/// A notice of `text` in the chat `conversation_id`, written at `at`.
fn notice(conversation_id: &str, text: &str, at: i64) -> EvyMessage {
    EvyMessage {
        id: new_id(),
        revision: 1,
        conversation_id: conversation_id.to_owned(),
        created_at_ms: at,
        kind: MessageKind::Notice,
        subject: text.to_owned(),
        text: text.to_owned(),
        progress: None,
        buttons: Vec::new(),
        details: None,
        open: false,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_loads_with_its_conversation_in_time_order() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let chat = host.plant().await;
    let between = notice(
        &chat,
        "between the turns",
        host.saved_turns(&chat)[0].started_at_ms + 1,
    );
    let mut after = notice(&chat, "after them", now_ms() + FX.scheduling.missed.hour_ms);
    after.buttons = vec![MessageButton::answer("again", "Try again")];
    after.progress = Some("a line".to_owned());
    after.details = Some("the raw error".to_owned());
    after.open = true;
    host.prompt(Some(&chat), &FX.recall.code.ask).await.ok();
    for message in [&after, &between, &notice("elsewhere", "not here", 1)] {
        host.store.save_message(message).unwrap();
    }
    let opened = host.open(&chat).await;
    assert_eq!(opened.messages, [between, after]);
    let started: Vec<i64> = opened.turns.iter().map(|turn| turn.started_at_ms).collect();
    assert!(started[0] < opened.messages[0].created_at_ms);
    assert!(started[1] < opened.messages[1].created_at_ms);
    host.shutdown().await;
    drop(host);

    let mut host = fixture.ready().await;
    assert_eq!(host.open(&chat).await, opened);
    host.shutdown().await;
    fixture.assert_intact();
}

/// Sync sends what the feed announces and what `records` holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_message_stays_on_this_host() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut a, mut b, ..) = synced_pair(tmp.path(), None, None).await;
    let chat = a.plant().await;
    let mut feed = a.store.subscribe();
    let records = a.store.counts().unwrap().records;
    let said = notice(&chat, "only here", now_ms());
    a.store.save_message(&said).unwrap();
    assert!(feed.try_recv().is_err(), "sync was told");
    assert_eq!(a.store.counts().unwrap().records, records);

    // What is written after it arrives, and it does not.
    a.prompt(Some(&chat), &FX.recall.code.ask).await.ok();
    wait_until("both turns are on the other computer", || {
        b.turn_ids(&chat).len() == 2
    })
    .await;
    assert_eq!(b.open(&chat).await.messages, []);
    assert_eq!(a.open(&chat).await.messages, [said]);
    a.shutdown().await;
    b.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_with_no_conversation_starts_a_new_local_one() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let earlier = host.plant().await;
    let said = notice(&new_id(), "EVY is ready.", now_ms() + 1);
    host.store.save_message(&said).unwrap();
    let chat = said.conversation_id.clone();

    let listed = host.list().await;
    let ids: Vec<&str> = listed.iter().map(|chat| chat.id.as_str()).collect();
    assert_eq!(ids, [chat.as_str(), &earlier], "the latest is first");
    assert_eq!(listed[0].title, REPAIR_TEXT.messages.conversation);
    assert_eq!(listed[0].turn_count, 0);
    let opened = host.open(&chat).await;
    assert_eq!((opened.title, opened.turns.len()), (None, 0));
    assert_eq!(opened.messages, [said]);
    assert!(host.store.conversation(&chat).unwrap().is_none());

    // It is a chat like any other once I type in it.
    host.prompt(Some(&chat), &FX.prompts.greeting).await.ok();
    let listed = host.list().await;
    assert_eq!(listed.len(), 2, "{listed:?}");
    let saved = listed.iter().find(|listed| listed.id == chat).unwrap();
    assert_eq!(saved.title, FX.prompts.greeting);
    assert_eq!(host.open(&chat).await.messages.len(), 1);
    host.shutdown().await;
    fixture.assert_intact();
}
