//! What the browser tools need, as the fixes know it. [`super::browser_tools`] keeps it true.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use evy_contracts::fill;
use evy_contracts::parts::{FixKind, REPAIR_TEXT};
use tokio::sync::{oneshot, watch};

use super::fixes_state::{Applies, FixFailed, FixHandler, FixWork, Need, ToolNeed};
use crate::deps;
use crate::deps::installs::held_by;
use crate::deps::progress::ProgressSink;
use crate::disk::blocking;
use crate::runtime::browser::{Browsers, expected_label, server_tool};
use crate::tools::permissions::CheckReply;

/// What the browser tools need besides their server. No tool of `config/dependencies.json` has this name.
pub(super) const BROWSER: &str = "browser";

pub(super) struct BrowserState {
    /// Why the browser server cannot run, as the last look at the tools found it, until one finds it
    /// there (`None`).
    server_trouble: watch::Sender<Option<String>>,
    /// Why there were no browser tools, when I was told so last.
    pub(super) told_off: Option<String>,
    /// `None`: nothing looks for one.
    pub(super) browsers: Option<Arc<dyn Browsers>>,
    /// The last look found one.
    there: Arc<AtomicBool>,
    /// The calls that wait for a look. The first that ends answers them all.
    pub(super) asking: Vec<BrowserCall>,
    /// The generation of the paused turn whose agent was started again to find the browser.
    pub(super) started_for: Option<u64>,
}

/// A call of a browser tool on a launch that found no browser.
pub(super) struct BrowserCall {
    pub generation: u64,
    pub session: String,
    pub tool: String,
    pub reply: oneshot::Sender<CheckReply>,
}

impl BrowserState {
    pub(super) fn new(browsers: Option<Arc<dyn Browsers>>) -> BrowserState {
        let not_there = REPAIR_TEXT.fix.record.not_installed.clone();
        BrowserState {
            server_trouble: watch::Sender::new(Some(not_there)),
            told_off: None,
            browsers,
            there: Arc::default(),
            asking: Vec::new(),
            started_for: None,
        }
    }

    pub(super) fn set_server_trouble(&self, trouble: Option<String>) {
        self.server_trouble.send_replace(trouble);
    }

    pub(super) fn set_there(&self, there: bool) {
        self.there.store(there, Ordering::SeqCst);
    }

    /// The browser, which EVY installs at the first call that needs it.
    pub(super) fn browser_need(&self) -> Option<Need> {
        let browsers = self.browsers.clone()?;
        Some(Need {
            tool: BROWSER.to_owned(),
            name: expected_label().unwrap_or(BROWSER).to_owned(),
            kind: FixKind::Install,
            handler: FixHandler::Work(Arc::new(Install(browsers.clone()))),
            need: Arc::new(AnyBrowser {
                browsers,
                there: self.there.clone(),
            }),
        })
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

#[derive(Debug)]
struct AnyBrowser {
    browsers: Arc<dyn Browsers>,
    there: Arc<AtomicBool>,
}

#[async_trait]
impl ToolNeed for AnyBrowser {
    fn missing(&self) -> Option<String> {
        let there = self.there.load(Ordering::SeqCst);
        (!there).then(|| REPAIR_TEXT.browser.missing.clone())
    }

    async fn check(&self) -> Result<(), String> {
        let browsers = self.browsers.clone();
        let look = blocking("looking for a browser", move || Ok(browsers.any()));
        let there = look.await.map_err(|error| format!("{error:#}"))?;
        let not_there = &REPAIR_TEXT.fix.record.not_installed;
        there.then_some(()).ok_or_else(|| not_there.clone())
    }
}

/// Installs the browser that EVY brings.
#[derive(Debug)]
struct Install(Arc<dyn Browsers>);

#[async_trait]
impl FixWork for Install {
    fn applies(&self) -> Applies {
        self.0.by_hand().map_or(Applies::Yes, Applies::TellMe)
    }

    async fn run(&self, progress: ProgressSink) -> Result<(), FixFailed> {
        let installed = self.0.install(&progress).await;
        installed.map_err(|error| FixFailed {
            reason: format!("{error:#}"),
            held: held_by(&error),
        })
    }
}
