//! The scenes in which EVY asks a permission question.

use anyhow::Result;
use evy_contracts::runtime_names::RuntimeKind;
use evy_host::api::{
    ActiveTurn, ApprovalChoice, ApprovalFact, ApprovalKey, ApprovalKind, ApprovalRisk,
    ApprovalView, Event, OwnerDecision, RuntimeState,
};
use evy_host::fresh::now_ms;

use crate::{Scene, add_conversation, ferry, me, rich_snapshot, seed};

struct Ask<'a> {
    request: &'a str,
    conversation: &'a str,
    runtime: RuntimeKind,
    scheduled: bool,
    kind: ApprovalKind,
    risk: ApprovalRisk,
    category: &'a str,
    remembers: Option<&'a str>,
    question: &'a str,
    explanation: &'a str,
    effect: &'a [(&'a str, &'a str)],
    details: String,
    choices: &'a [(OwnerDecision, &'a str)],
    secs_left: i64,
}

impl Ask<'_> {
    fn view(&self) -> ApprovalView {
        ApprovalView {
            request: ApprovalKey(self.request.into()),
            conversation_id: self.conversation.into(),
            runtime: self.runtime,
            scheduled: self.scheduled,
            kind: self.kind,
            risk: self.risk,
            category: self.category.into(),
            remembers: self.remembers.map(str::to_string),
            question: self.question.into(),
            explanation: self.explanation.into(),
            effect: self
                .effect
                .iter()
                .map(|(label, value)| ApprovalFact {
                    label: (*label).into(),
                    value: (*value).into(),
                })
                .collect(),
            details: self.details.clone(),
            details_clipped: false,
            choices: self
                .choices
                .iter()
                .map(|(decision, label)| ApprovalChoice {
                    decision: *decision,
                    label: (*label).into(),
                })
                .collect(),
            expires_at_ms: now_ms() + self.secs_left * 1_000,
        }
    }
}

fn asking_in_ferry(
    scene: &mut Scene,
    prompt: &str,
    runtime: RuntimeKind,
    reply: &[&str],
    questions: Vec<ApprovalView>,
) -> Result<()> {
    seed(&scene.store, 2);
    let snapshot = rich_snapshot(&scene.store);
    scene.set_snapshot(|s| {
        *s = snapshot;
        s.selected_runtime = runtime;
        s.runtime.kind = runtime;
        s.runtime.state = RuntimeState::Busy;
        s.active_turn = Some(ActiveTurn {
            stage: evy_host::api::TurnStage::Sent,
            conversation_id: ferry().into(),
            message_id: None,
            runtime,
            user_text: prompt.into(),
            started_at_ms: now_ms() - 3_000,
            cancelling: false,
            scheduled: false,
        });
    });
    scene.send(Event::StoreChanged);
    scene.cx.run_until_parked();
    scene.open_conversation(ferry())?;
    scene.stream(ferry(), prompt, runtime, reply);
    scene.cx.run_until_parked();
    scene.set_snapshot(move |s| s.pending_approvals = questions);
    scene.cx.run_until_parked();
    Ok(())
}

/// Hermes asks to apply a long, high-risk diff: the details scroll, the buttons stay put.
pub(crate) fn scene_hermes_diff(scene: &mut Scene) -> Result<()> {
    let mut lines = vec![
        "Hermes · patch".to_string(),
        "--- a/trip-planner/booking.py".to_string(),
        "+++ b/trip-planner/booking.py".to_string(),
        "@@ -12,31 +12,48 @@ def book_ferry(route, date, passengers):".to_string(),
    ];
    for n in 0..48 {
        lines.push(format!(
            "+    fare_{n} = quote(route, date, passengers, seat_class=\"economy\", retries={n})"
        ));
        if n % 3 == 0 {
            lines.push(format!("-    fare_{n} = quote(route, date)"));
        }
    }
    let ask = Ask {
        request: "hermes-diff",
        conversation: ferry(),
        runtime: RuntimeKind::Hermes,
        scheduled: false,
        kind: ApprovalKind::Action,
        risk: ApprovalRisk::High,
        category: "code",
        remembers: None,
        question: "Can EVY change booking.py in my trip planner?",
        explanation: "It rewrites how fares are fetched. This change runs my code the next time you book.",
        effect: &[
            ("File", "trip-planner/booking.py"),
            ("Change", "48 lines added, 16 removed"),
        ],
        details: lines.join("\n"),
        choices: &[
            (OwnerDecision::Approve, "Apply change"),
            (OwnerDecision::Decline, "Don't change"),
        ],
        secs_left: 72,
    };
    asking_in_ferry(
        scene,
        "Make the ferry booking script retry when a fare lookup fails",
        RuntimeKind::Hermes,
        &["I've prepared the change to `booking.py`."],
        vec![ask.view()],
    )?;
    scene.click("approval-details-toggle")
}

pub(crate) fn scene_options(scene: &mut Scene) -> Result<()> {
    let send = Ask {
        request: "send-email",
        conversation: ferry(),
        runtime: RuntimeKind::Pi,
        scheduled: false,
        kind: ApprovalKind::Action,
        risk: ApprovalRisk::Medium,
        category: "email",
        remembers: Some("email actions for alice@example.com"),
        question: "Send this email to Alice Chen at alice@example.com?",
        explanation: "I asked for a draft, so sending is a separate step.",
        effect: &[
            ("To", "Alice Chen <alice@example.com>"),
            ("Subject", "Naxos on Friday"),
            (
                "Message",
                "The 6 pm flight works for me. Shall we go together? I'll bring the ferry \
                 booking code ZX-4471.",
            ),
            ("Attachment", "packing-list.md"),
        ],
        details: "Pi · send_email\nto: alice@example.com\nattachments: 1".into(),
        choices: &[
            (OwnerDecision::Approve, "Send"),
            (OwnerDecision::Remember, "Send and allow email actions"),
            (OwnerDecision::Decline, "Cancel"),
        ],
        secs_left: 118,
    };
    let balance = Ask {
        request: "read-balance",
        kind: ApprovalKind::Access,
        category: "bank balance",
        remembers: None,
        question: "Can EVY read the balance of my account ending in 4821?",
        details: "Pi · bank.read_balance\naccount: ending in 4821".into(),
        ..send
    };
    asking_in_ferry(
        scene,
        "Email Alice about the 6 pm flight and check I can afford the trip",
        RuntimeKind::Pi,
        &["Here's the draft. "],
        vec![send.view(), balance.view(), {
            let mut booking = balance.view();
            booking.request = ApprovalKey("book-table".into());
            booking
        }],
    )
}

/// An email EVY is about to send from one of my Google accounts, in the words of
/// `config/contracts/approval-text.json`.
pub(crate) fn scene_google_send(scene: &mut Scene) -> Result<()> {
    let message = "Hi Alice,\n\nThe 6 pm flight works for me. Shall we go together?\n\nI'll bring \
                   the ferry booking.\n\nAlex";
    let send = Ask {
        request: "google-send",
        conversation: ferry(),
        runtime: RuntimeKind::Pi,
        scheduled: false,
        kind: ApprovalKind::Action,
        risk: ApprovalRisk::Medium,
        category: "email",
        remembers: Some("Sending email from alex@example.com to anyone"),
        question: "Can EVY send this email from alex@example.com?",
        explanation: "Nothing changes until I approve. Approving covers this one action, exactly as shown.",
        effect: &[
            ("Account", "alex@example.com"),
            ("To", "alice@example.com"),
            ("Subject", "Naxos on Friday"),
            ("Text", message),
        ],
        details: "Pi asked to use mcp__evy__email_send.".into(),
        choices: &[
            (OwnerDecision::Approve, "Allow"),
            (OwnerDecision::Remember, "Allow and remember"),
            (OwnerDecision::Decline, "Don't allow"),
        ],
        secs_left: 110,
    };
    asking_in_ferry(
        scene,
        "Tell Alice the 6 pm flight works, from my own address",
        RuntimeKind::Pi,
        &["Here's what I'd send."],
        vec![send.view()],
    )
}

/// A question from a schedule that ran in another chat, opened through the background-chat link.
pub(crate) fn scene_background_opened(scene: &mut Scene) -> Result<()> {
    seed(&scene.store, 3);
    let quiz = "weekly-plan";
    let prompt = "Every Monday at 8: plan my week from my calendar";
    let now = now_ms();
    add_conversation(
        &scene.store,
        me(),
        quiz,
        "Weekly plan",
        now - 3 * 24 * 60 * 60_000,
    );
    let snapshot = rich_snapshot(&scene.store);
    let ask = Ask {
        request: "calendar",
        conversation: quiz,
        runtime: RuntimeKind::Pi,
        scheduled: true,
        kind: ApprovalKind::Access,
        risk: ApprovalRisk::Low,
        category: "calendar",
        remembers: Some("reading the Work calendar"),
        question: "Can EVY read my Work calendar for next week?",
        explanation: "My Monday schedule plans the week from it. This only lets EVY read events.",
        effect: &[("Calendar", "Work"), ("Dates", "Dec 14 to Dec 20")],
        details: "Pi · calendar.list_events\ncalendar: work\nrange: 2026-12-14..2026-12-20".into(),
        choices: &[
            (OwnerDecision::Approve, "Allow this read"),
            (OwnerDecision::Remember, "Always allow reading Work"),
            (OwnerDecision::Decline, "Don't allow"),
        ],
        secs_left: 96,
    };
    scene.set_snapshot(|s| {
        *s = snapshot;
        s.runtime.state = RuntimeState::Busy;
        s.active_turn = Some(ActiveTurn {
            stage: evy_host::api::TurnStage::Sent,
            conversation_id: quiz.into(),
            message_id: None,
            runtime: RuntimeKind::Pi,
            user_text: prompt.into(),
            started_at_ms: now - 4_000,
            cancelling: false,
            scheduled: true,
        });
        s.pending_approvals = vec![ask.view()];
    });
    scene.send(Event::StoreChanged);
    scene.cx.run_until_parked();
    scene.open_conversation(ferry())?;
    scene.send(Event::TurnStarted {
        conversation_id: quiz.into(),
        turn_id: format!("{quiz}-scheduled"),
        message_id: None,
        user_text: prompt.into(),
        runtime: RuntimeKind::Pi,
        scheduled: true,
        started_at_ms: now_ms(),
        title: "Weekly plan".into(),
    });
    scene.cx.run_until_parked();
    scene.click("show-reply")
}
