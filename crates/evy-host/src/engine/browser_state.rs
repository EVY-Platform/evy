//! What the browser tools need, as the fixes know it. [`super::browser_tools`] keeps it true.

use std::sync::Arc;

use async_trait::async_trait;
use evy_contracts::fill;
use evy_contracts::parts::{FixKind, REPAIR_TEXT};
use tokio::sync::watch;

use super::fixes_state::{FixHandler, Need, ToolNeed};
use crate::deps;
use crate::runtime::browser::server_tool;

pub(super) struct BrowserState {
    /// Why the browser server cannot run, as the last look at the tools found it, until one finds it
    /// there (`None`).
    server_trouble: watch::Sender<Option<String>>,
    /// Why there were no browser tools, when I was told so last.
    pub(super) told_off: Option<String>,
}

impl BrowserState {
    pub(super) fn new() -> BrowserState {
        let not_there = REPAIR_TEXT.fix.record.not_installed.clone();
        BrowserState {
            server_trouble: watch::Sender::new(Some(not_there)),
            told_off: None,
        }
    }

    pub(super) fn set_server_trouble(&self, trouble: Option<String>) {
        self.server_trouble.send_replace(trouble);
    }

    /// The browser server. It is no part of EVY, and only the browser tools wait for its fix.
    pub(super) fn server_need(&self) -> Need {
        let tool = server_tool();
        let label = deps::registry().and_then(|registry| registry.label(tool));
        let name = label.unwrap_or(tool).to_owned();
        Need {
            tool: tool.to_owned(),
            kind: FixKind::Reinstall,
            handler: FixHandler::Tool(tool.to_owned()),
            need: Arc::new(Server {
                name: name.clone(),
                trouble: self.server_trouble.subscribe(),
            }),
            name,
        }
    }
}

#[derive(Debug)]
struct Server {
    name: String,
    trouble: watch::Receiver<Option<String>>,
}

#[async_trait]
impl ToolNeed for Server {
    fn missing(&self) -> Option<String> {
        let reason = self.trouble.borrow().clone()?;
        let values = [("name", &*self.name), ("reason", &reason)];
        Some(fill(&REPAIR_TEXT.states.not_working, &values))
    }

    async fn check(&self) -> Result<(), String> {
        self.trouble.borrow().clone().map_or(Ok(()), Err)
    }
}
