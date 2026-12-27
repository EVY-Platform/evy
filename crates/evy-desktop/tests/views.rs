//! `#[gpui::test]` view tests. The root view gets fabricated `EngineHandle` parts (channels, a
//! snapshot watch, a `done` oneshot); there is no engine. Saved chats come from a fake history
//! responder (`support/history.rs`) that the test seeds through a temp `Store` and can hold, fail
//! or release request by request.
//!
//! `views/harness.rs` opens the app and `views/fixture.rs` holds its values; each other module is one
//! group of tests.

#![expect(clippy::unwrap_used, reason = "test code")]

#[path = "support/history.rs"]
mod history_support;
#[path = "support/prompts.rs"]
mod prompts;

#[path = "views/accounts_section.rs"]
mod accounts_section;
#[path = "views/answers_section.rs"]
mod answers_section;
#[path = "views/approval_prompt.rs"]
mod approval_prompt;
#[path = "views/fixture.rs"]
mod fixture;
#[path = "views/harness.rs"]
mod harness;
#[path = "views/messages.rs"]
mod messages;
#[path = "views/model_section.rs"]
mod model_section;
#[path = "views/permissions_panel.rs"]
mod permissions_panel;
#[path = "views/reads.rs"]
mod reads;
#[path = "views/replies.rs"]
mod replies;
#[path = "views/runtime.rs"]
mod runtime;
#[path = "views/start.rs"]
mod start;
#[path = "views/steering.rs"]
mod steering;
#[path = "views/tools_panel.rs"]
mod tools_panel;
#[path = "views/waiting.rs"]
mod waiting;
#[path = "views/window.rs"]
mod window;
