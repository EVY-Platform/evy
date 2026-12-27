//! What the browser tools need, as the fixes know it. [`super::browser_tools`] keeps it true.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use evy_contracts::fill;
use evy_contracts::parts::{FixKind, REPAIR_TEXT};
use tokio::sync::{oneshot, watch};

use super::fixes_state::{Applies, FixFailed, FixHandler, FixWork, Need, Target, ToolNeed};
use crate::deps;
use crate::deps::installs::held_by;
use crate::deps::progress::ProgressSink;
use crate::disk::blocking;
use crate::runtime::browser::{OwnersBrowsers, server_tool};
use crate::tools::permissions::CheckReply;

/// What the browser tools need besides their server. No tool of `config/dependencies.json` has this name.
pub(super) const BROWSER: &str = "browser";

/// The browser, for the fixes.
pub(super) fn browser_target() -> Target {
    Target::Tool(BROWSER.to_owned())
}

/// The browser server, for the fixes.
pub(super) fn server_target() -> Target {
    Target::Tool(server_tool().to_owned())
}

pub(super) struct BrowserState {
    /// Why the browser server cannot run, as the last look at the tools found it. `None`: it is there.
    pub(super) server_trouble: watch::Sender<Option<String>>,
    /// Why there were no browser tools, when I was told so last.
    pub(super) told_off: Option<String>,
    /// The calls that wait for a look. The first that ends answers them all.
    pub(super) asking: Vec<BrowserCall>,
}

/// A call of a browser tool on a launch that found no browser.
pub(super) struct BrowserCall {
    pub generation: u64,
    pub session: String,
    pub tool: String,
    pub reply: oneshot::Sender<CheckReply>,
}

impl BrowserState {
    pub(super) fn new() -> BrowserState {
        let not_there = REPAIR_TEXT.fix.record.not_installed.clone();
        BrowserState {
            server_trouble: watch::Sender::new(Some(not_there)),
            told_off: None,
            asking: Vec::new(),
        }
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

/// Any browser that the tools can drive, of which EVY installs one at the first call that needs it.
pub(super) fn browser_need(browsers: OwnersBrowsers) -> Need {
    let name = browsers.expected_label().to_owned();
    let browser = Arc::new(AnyBrowser {
        browsers,
        there: AtomicBool::new(false),
    });
    Need {
        tool: BROWSER.to_owned(),
        name,
        kind: FixKind::Install,
        handler: FixHandler::Work(browser.clone()),
        need: browser,
    }
}

#[derive(Debug)]
struct AnyBrowser {
    browsers: OwnersBrowsers,
    /// The last look found one.
    there: AtomicBool,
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
        self.there.store(there, Ordering::SeqCst);
        let not_there = &REPAIR_TEXT.fix.record.not_installed;
        there.then_some(()).ok_or_else(|| not_there.clone())
    }
}

#[async_trait]
impl FixWork for AnyBrowser {
    fn applies(&self) -> Applies {
        let by_hand = self.browsers.by_hand();
        by_hand.map_or(Applies::Yes, |text| Applies::TellMe(text.to_owned()))
    }

    async fn run(&self, progress: ProgressSink) -> Result<(), FixFailed> {
        let installed = self.browsers.install(&progress).await;
        installed.map_err(|error| FixFailed {
            reason: format!("{error:#}"),
            held: held_by(&error),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::HostConfig;
    use crate::deps::environment::HostEnvironment;
    use crate::runtime::browser::{idle_target, put_browser};

    /// It says so without a look of its own, on the loop.
    #[tokio::test]
    async fn a_browser_is_missing_until_a_look_finds_one() {
        let home = tempfile::tempdir().unwrap();
        put_browser(home.path());
        let owner = HostEnvironment::from_vars([("HOME".into(), home.path().into())]);
        let config = HostConfig::new("browser", home.path(), idle_target(home.path()));
        let browsers = OwnersBrowsers::new(&config, &owner).unwrap();
        let need = browser_need(browsers).need;
        assert_eq!(need.missing().as_ref(), Some(&REPAIR_TEXT.browser.missing));
        assert_eq!(need.check().await, Ok(()));
        assert_eq!(need.missing(), None);
    }
}
