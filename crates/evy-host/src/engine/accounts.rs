//! My Google account: connecting it, removing it, and giving both agents Google's servers or taking
//! them away. The agents then use the account themselves ([`crate::tools::google::forward`]).

use evy_contracts::fill;
use evy_contracts::runtime_names::RuntimeKind;
use tokio_util::sync::CancellationToken;

use super::accounts_state::{AccountsMsg, SigningIn};
use super::texts::TEXT;
use super::{Core, TaskMsg};
use crate::api::{Event, StoreName};
use crate::channel;
use crate::config::Component;
use crate::store::settings_keys;
use crate::tools::google::Revocation;

impl Core {
    /// Reads the sign-in off the loop: the system's secret store may ask me first.
    pub(super) fn load_accounts(&mut self) {
        let google = self.accounts.google.clone();
        let tasks = self.tasks_tx.clone();
        let changed = || TaskMsg::Accounts(AccountsMsg::Changed);
        google.when_changed(move || channel::tell(&tasks, changed()));
        let read = |failure| TaskMsg::Accounts(AccountsMsg::Read { failure });
        self.spawn_task(
            async move {
                google.load().await;
                read(google.shown().failure)
            },
            move |panic| read(Some(panic)),
        );
    }

    /// Opens Google's sign-in page, in place of one that is open.
    pub(super) fn connect_google(&mut self) {
        let op = self.next_op();
        let google = self.accounts.google.clone();
        let tasks = self.tasks_tx.clone();
        let stop = CancellationToken::new();
        let wait = stop.clone();
        let signed_in = move |result| TaskMsg::Accounts(AccountsMsg::SignedIn { op, result });
        self.spawn_task(
            async move {
                let connected = async {
                    let sign_in = google.sign_in().await?;
                    let page = sign_in.page.clone();
                    let ready = AccountsMsg::PageReady { op, page };
                    channel::tell(&tasks, TaskMsg::Accounts(ready));
                    google.finish(sign_in, &wait).await
                };
                signed_in(connected.await.map_err(|e| format!("{e:#}")))
            },
            move |panic| signed_in(Err(panic)),
        );
        self.accounts.failure = None;
        self.accounts.signing_in = Some(SigningIn {
            op,
            _wait: stop.drop_guard(),
        });
    }

    pub(super) fn disconnect_google(&mut self) {
        let google = self.accounts.google.clone();
        let removed = |result| TaskMsg::Accounts(AccountsMsg::Removed(result));
        self.accounts.failure = None;
        self.spawn_task(
            async move {
                let result = google.disconnect().await;
                removed(result.map_err(|e| format!("{e:#}")))
            },
            move |panic| removed(Err(panic)),
        );
    }

    pub(super) fn on_accounts(&mut self, msg: AccountsMsg) {
        let texts = &TEXT.accounts;
        match msg {
            AccountsMsg::Changed | AccountsMsg::Read { failure: None } => {}
            AccountsMsg::Read { failure: Some(why) } => {
                let line = format!("my Google account could not be read: {why}");
                self.log.warn(Component::Engine, line);
            }
            AccountsMsg::PageReady { op, page } => {
                if (self.accounts.signing_in.as_ref()).is_some_and(|open| open.op == op) {
                    self.emit(Event::OpenPage(page));
                }
            }
            AccountsMsg::SignedIn { op, result } => {
                // One that a newer sign-in took the place of says nothing.
                if (self.accounts.signing_in.take_if(|open| open.op == op)).is_some() {
                    self.account_changed(result, &texts.not_connected);
                }
            }
            AccountsMsg::Removed(result) => self.account_changed(result, &texts.not_removed),
        }
    }

    fn account_changed(&mut self, result: Result<Revocation, String>, failed: &str) {
        let (failure, line) = match result {
            Ok(Revocation::Ended) => return,
            // The log never has an address of mine.
            Ok(Revocation::StillAtGoogle { address, why }) => (
                fill(&TEXT.accounts.still_at_google, &[("account", &address)]),
                format!("Google did not end the sign-in of an account I removed: {why}"),
            ),
            Err(why) => {
                let failure = fill(failed, &[("reason", &why)]);
                (failure.clone(), failure)
            }
        };
        self.log.warn(Component::Engine, line);
        self.accounts.failure = Some(failure);
    }

    /// Gives both agents the account that is connected, or takes it from them, and starts the one in use
    /// again with it. It does so too when the secret store answered later than the agent asked. It waits
    /// for a task that runs, and for everything else that uses the agents.
    pub(super) fn use_account(&mut self) {
        let Ok(account) = self.accounts.google.usable() else {
            return;
        };
        if self.agents_are_busy().is_some() {
            return;
        }
        let late = self.accounts.google.was_asked_early();
        if account == self.accounts.given && !late {
            return;
        }
        let saved = match &account {
            Some(address) => (self.store).set_setting(settings_keys::google_account(), address),
            None => self.store.remove_setting(settings_keys::google_account()),
        };
        if let Err(e) = saved {
            return self.store_failed(StoreName::Chat, &e);
        }
        let connected = account.is_some();
        self.accounts.given = account;
        let line = if connected {
            "the agents have my Google account now"
        } else {
            "the agents have no Google account now"
        };
        self.log.info(Component::Engine, line);
        for kind in RuntimeKind::ALL {
            self.adapter(kind).use_google(connected);
        }
        self.restart_by_me();
    }
}
