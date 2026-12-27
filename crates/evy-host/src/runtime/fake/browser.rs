//! The browser server and the browser of a [`FakeAdapter`], both there unless a test says so.

use std::sync::Arc;

use evy_contracts::fill;
use tokio::sync::Notify;

use super::FakeAdapter;
use crate::deps::installs::MESSAGES;
use crate::deps::progress::ProgressSink;
use crate::runtime::browser::{BrowserTools, Off, ServerInstall, server_tool};

#[derive(Default)]
pub(super) struct BrowserKnobs {
    /// Why the server cannot be installed. `None`: it is there.
    no_server: Option<String>,
    /// The next install of the server waits for this.
    install_gate: Option<Arc<Notify>>,
    install: Option<ServerInstall>,
    installs: usize,
    no_browser: bool,
}

impl FakeAdapter {
    /// The browser server is not there, and no install brings it, for `why`.
    pub fn lose_browser_server(&self, why: &str) {
        self.knobs().browser.no_server = Some(why.to_owned());
    }

    /// The browser server is there from the next start on.
    pub fn find_browser_server(&self) {
        self.knobs().browser.no_server = None;
    }

    /// The next install of the browser server waits until the returned gate is notified (`notify_one`), or
    /// is ended.
    pub fn hold_browser_server_install(&self) -> Arc<Notify> {
        let gate = Arc::new(Notify::new());
        self.knobs().browser.install_gate = Some(gate.clone());
        gate
    }

    /// How often a `prepare` tried to install the browser server.
    pub fn browser_server_installs(&self) -> usize {
        self.knobs().browser.installs
    }

    /// Whether the next start finds a browser.
    pub fn has_browser(&self, there: bool) {
        self.knobs().browser.no_browser = !there;
    }

    pub(super) fn browser_tools(&self) -> BrowserTools {
        let knobs = self.knobs();
        match &knobs.browser.no_server {
            Some(why) => BrowserTools::Off(Off {
                reason: why.clone(),
                details: why.clone(),
            }),
            None => BrowserTools::preferred(!knobs.browser.no_browser),
        }
    }

    pub(super) async fn install_browser_server(&self, progress: &ProgressSink) {
        let install = ServerInstall::default();
        let gate = {
            let mut knobs = self.knobs();
            let held = self.holds.reason(server_tool()).is_some();
            if knobs.browser.no_server.is_none() || held {
                return;
            }
            knobs.browser.installs += 1;
            knobs.browser.install = Some(install.clone());
            knobs.browser.install_gate.take()
        };
        let work = async {
            if let Some(gate) = gate {
                let values = [("tool", "browser support"), ("step", "downloading")];
                progress.report(fill(&MESSAGES.installing, &values));
                gate.notified().await;
            }
        };
        if let Err(why) = install.run(work).await {
            self.knobs().browser.no_server = Some(why);
        }
    }

    pub(super) fn browser_server_install(&self) -> Option<ServerInstall> {
        self.knobs()
            .browser
            .install
            .clone()
            .filter(ServerInstall::runs)
    }
}
