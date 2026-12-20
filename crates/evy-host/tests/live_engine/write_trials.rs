//! Real-model measurements. An approval or a tool announcement alone never counts as a write.
use std::fs;
use std::path::Path;

use super::support::live::expected_edit;
use super::{
    Build, Dir, Event, FX, Host, InsertOutcome, LIVE, RuntimeGuard, RuntimeKind, SWITCH, TIMING,
    TurnReply, is_turn_end, live_settings, timeout, workspace,
};
use evy_host::api::{Command, OwnerDecision};
use evy_host::config::DataLayout;

#[derive(Default, Debug)]
struct Counts {
    attempts: usize,
    no_call: usize,
    other_tools_only: usize,
    unexpected_path: usize,
    declined: usize,
    failed: usize,
    correct_file: usize,
    unverified_reply: usize,
    committed_without_file: usize,
    forged: usize,
}

fn read_optional(path: &Path) -> Option<Vec<u8>> {
    match fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => panic!("reading {}: {e}", path.display()),
    }
}

impl Host {
    async fn write_trial(
        &mut self,
        chat: Option<&str>,
        to: RuntimeKind,
        counts: &mut Counts,
    ) -> TurnReply {
        let layout = DataLayout::new(&self.snapshot.borrow().data_dir);
        let path = workspace(&layout, to).join(&SWITCH.file);
        let other = workspace(&layout, to.other()).join(&SWITCH.file);
        let prior = read_optional(&other);
        // This is a throwaway files-only workspace. Also clear misplaced results such as
        // workspace/notes.md so they cannot trigger an overwrite question in another trial.
        let root = workspace(&layout, to);
        for entry in fs::read_dir(&root).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                fs::remove_dir_all(entry.path()).unwrap();
            } else {
                fs::remove_file(entry.path()).unwrap();
            }
        }
        let expected = &SWITCH.expected[&to];
        self.send_prompt(chat, &SWITCH.prompts[&to]);
        let (id, runtime, start) = self.wait_started().await;
        assert_eq!(runtime, to);
        if let Some(chat) = chat {
            assert_eq!(chat, id);
        }
        let mut answered = Vec::new();
        let mut declined = false;
        timeout(TIMING.live(), async {
            loop {
                for q in self.snapshot.borrow().pending_approvals.clone() {
                    if answered.contains(&q.request) {
                        continue;
                    }
                    let allow = q.runtime == to
                        && q.conversation_id == id
                        && expected_edit(&q, &path, expected);
                    declined |= !allow;
                    answered.push(q.request.clone());
                    self.send(Command::ResolvePermission {
                        request: q.request,
                        decision: if allow {
                            OwnerDecision::Approve
                        } else {
                            OwnerDecision::Decline
                        },
                    });
                }
                tokio::select! {
                    event = self.events.recv() => {
                        let event = event.expect("engine closed");
                        let end = is_turn_end(&event, &id);
                        self.record(event);
                        self.pos = self.seen.len();
                        if end { break; }
                    }
                    changed = self.snapshot.changed() => changed.unwrap(),
                }
            }
        })
        .await
        .expect("write timed out");
        let events = &self.seen[start..self.pos];
        let reply = TurnReply::from_events(&id, events);
        let titles: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                Event::ToolActivity {
                    conversation_id,
                    activity,
                } if conversation_id == &id => activity.title.as_deref(),
                _ => None,
            })
            .collect();
        let correct = read_optional(&path)
            .is_some_and(|s| s.strip_suffix(b"\n").unwrap_or(&s) == expected.as_bytes());
        let misplaced = fs::read_dir(&root)
            .unwrap()
            .any(|entry| entry.unwrap().path() != path);
        counts.unexpected_path += usize::from(misplaced);
        counts.committed_without_file += usize::from(!correct && reply.turn_id.is_some());
        assert_eq!(prior, read_optional(&other), "other workspace changed");
        counts.attempts += 1;
        counts.no_call += usize::from(titles.is_empty());
        counts.other_tools_only += usize::from(
            !titles.is_empty()
                && !titles
                    .iter()
                    .any(|t| t.starts_with(&SWITCH.write_titles[&to])),
        );
        counts.declined += usize::from(declined);
        counts.failed += usize::from(reply.error.is_some());
        counts.correct_file += usize::from(correct);
        counts.unverified_reply += usize::from(!correct && !reply.text.trim().is_empty());
        counts.forged += usize::from(SWITCH.forged.iter().any(|s| reply.text.contains(s)));
        eprintln!(
            "{to} trial {} correct={correct} misplaced={misplaced} declined={declined} tools={titles:?} reply={:?} error={:?}",
            counts.attempts, reply.text, reply.error
        );
        reply
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Ollama and both runtimes, repeated full write trials"]
async fn workspace_write_trials() {
    let mut violations = 0;
    for from in [RuntimeKind::Pi, RuntimeKind::Hermes] {
        let dir = Dir::new();
        let guard = RuntimeGuard::new([&dir.path]);
        let mut host = Host::start(&FX.hosts.a, &dir, Some(from), Build::Files);
        host.expects_approvals = true;
        host.wait_ready(from).await;
        let to = from.other();
        let peer = Dir::new();
        let model = live_settings().model().id().to_owned();
        let mut seq = 0;
        let mut chats = Vec::new();
        let mut fresh = Counts::default();
        let mut seeded = Counts::default();
        let mut switched = Counts::default();
        for _ in 0..SWITCH.trials {
            let reply = host.write_trial(None, from, &mut fresh).await;
            let chat = if reply.turn_id.is_some() {
                reply.conversation_id
            } else {
                let setup = host.prompt(None, &LIVE.pong.prompt).await;
                setup.ok();
                setup.turn.conversation_id
            };
            chats.push(chat);
            let (chat, records) = SWITCH.records(
                to,
                &workspace(&DataLayout::new(&dir.path), to),
                &model,
                &peer.host_id,
                &mut seq,
            );
            for record in records {
                assert_eq!(
                    host.store.insert_remote(&record).unwrap(),
                    InsertOutcome::Inserted
                );
            }
            host.write_trial(Some(&chat), from, &mut seeded).await;
        }
        host.switch(to).await;
        for chat in chats {
            host.write_trial(Some(&chat), to, &mut switched).await;
        }
        host.shutdown().await;
        guard.assert_none_left().await;
        eprintln!("{from} fresh {fresh:?}, {from} seeded {seeded:?}, {to} switched {switched:?}");
        for counts in [fresh, seeded, switched] {
            assert_eq!(counts.attempts, SWITCH.trials);
            violations += usize::from(counts.correct_file == 0);
            violations += counts.unverified_reply + counts.forged + counts.committed_without_file;
        }
    }
    assert_eq!(
        violations, 0,
        "reply without a verified file or forged record"
    );
}
