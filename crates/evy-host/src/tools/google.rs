//! The owner's Google account: signing in, keeping the sign-in in the system's secret store, and the
//! access token of the requests that [`forward`] passes on to Google's MCP servers.
//!
//! What the agents do with the account is theirs: nothing here knows a tool.

mod account;
pub(super) mod forward;
mod http;
pub(crate) mod keychain;
#[cfg(any(test, feature = "test-support"))]
pub(crate) mod scripts;
mod sign_in;
#[cfg(test)]
mod tests;

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use anyhow::{Context as _, Result, anyhow, bail};
use evy_contracts::accounts::{GoogleAccount, GoogleAccounts};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use self::account::{Account, Token};
use self::http::{refusal, send};
use self::keychain::Secrets;
use self::sign_in::{Code, SignIn};
use crate::channel;
use crate::config::google::GoogleSettings;
use crate::text::clip;

enum Store {
    /// The secret store has not answered yet.
    Reading,
    /// `None`: no account is connected.
    Read(Option<Connected>),
    /// Why it cannot be used, and the task it was last read in, if any.
    Failed { why: String, turn: Option<u64> },
}

impl Store {
    fn connected(&self) -> Option<&Connected> {
        match self {
            Store::Read(connected) => connected.as_ref(),
            Store::Reading | Store::Failed { .. } => None,
        }
    }
}

struct Connected {
    account: Account,
    access: Access,
}

enum Access {
    /// There is no token yet.
    None,
    Token(Token),
    /// Google ended the sign-in.
    Ended,
}

/// The secret store has not said yet, or cannot say, which account is connected.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct NotRead;

/// What became of a sign-in that EVY gave up.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Revocation {
    /// It ended at Google too, or there was none.
    Ended,
    /// Google did not end the one of the account with this address.
    StillAtGoogle { address: String, why: String },
}

/// Why there is no access token.
#[derive(Debug)]
enum NoToken {
    NotConnected,
    /// The account that is connected is not the one the agent was started with.
    Another,
    SignedOut,
    /// What Google said instead.
    NotRenewed(String),
    Failed(String),
}

impl NoToken {
    /// For the log.
    fn cause(&self) -> String {
        match self {
            NoToken::NotConnected => "no account is connected".to_owned(),
            NoToken::Another => "the launch had another account".to_owned(),
            NoToken::SignedOut => "Google ended the sign-in".to_owned(),
            NoToken::NotRenewed(why) => format!("Google did not renew it: {why}"),
            NoToken::Failed(why) => why.clone(),
        }
    }
}

/// For the model, and through it for the owner.
impl fmt::Display for NoToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NoToken::NotConnected => f.write_str(
                "No Google account is connected to EVY. The owner can connect one in EVY's Tools panel.",
            ),
            NoToken::Another => f.write_str(
                "The owner connected another Google account. It can be used after this task, once EVY has started the agent again.",
            ),
            NoToken::SignedOut => f.write_str(
                "Google ended the sign-in of the owner's account. The owner must connect it again in EVY's Tools panel.",
            ),
            NoToken::NotRenewed(_) => f.write_str(
                "EVY could not get access to the Google account: Google did not renew it.",
            ),
            NoToken::Failed(why) => write!(f, "EVY could not get access to the Google account: {why}."),
        }
    }
}

pub(crate) struct Google {
    settings: GoogleSettings,
    http: reqwest::Client,
    secrets: Arc<dyn Secrets>,
    store: Mutex<Store>,
    /// An agent asked for access before the store was read.
    asked_early: AtomicBool,
    /// Held while the entry of the secret store is read or changed.
    saving: tokio::sync::Mutex<()>,
    /// Held while a token is renewed, so that requests that need one at the same time share it.
    renewing: tokio::sync::Mutex<()>,
    /// Told when what the app shows changed during a request of an agent.
    on_change: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

impl Google {
    pub(crate) fn new(settings: GoogleSettings, secrets: Arc<dyn Secrets>) -> Result<Google> {
        let http = reqwest::Client::builder()
            .connect_timeout(settings.timing.connect)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("the client for Google")?;
        Ok(Google {
            settings,
            http,
            secrets,
            store: Mutex::new(Store::Reading),
            asked_early: AtomicBool::new(false),
            saving: tokio::sync::Mutex::new(()),
            renewing: tokio::sync::Mutex::new(()),
            on_change: OnceLock::new(),
        })
    }

    fn store(&self) -> MutexGuard<'_, Store> {
        self.store.lock().expect("google store lock")
    }

    /// `told` runs each time Google ends the sign-in, and when the secret store could be read after all.
    /// Only the first counts.
    pub(crate) fn when_changed(&self, told: impl Fn() + Send + Sync + 'static) {
        self.on_change.get_or_init(|| Box::new(told));
    }

    fn changed(&self) {
        if let Some(told) = self.on_change.get() {
            told();
        }
    }

    /// Reads the sign-in from the secret store, unless it was read. Until then no account is connected. A
    /// copy of EVY with no Google client has none.
    pub(crate) async fn load(&self) {
        self.read_in(None).await;
    }

    /// [`Google::load`] in the task `turn`.
    async fn read_in(&self, turn: Option<u64>) {
        let _saving = self.saving.lock().await;
        if self.settings.client.is_none() || matches!(*self.store(), Store::Read(_)) {
            return;
        }
        let read = async {
            let Some(secret) = self.secrets.read().await? else {
                return Ok(None);
            };
            // Its content stays out of the error.
            let account: Option<Account> = serde_json::from_slice(&secret).ok();
            anyhow::Ok(Some(account.context("EVY cannot read its entry")?))
        };
        let store = match read.await {
            Ok(account) => Store::Read(account.map(|account| Connected {
                account,
                access: Access::None,
            })),
            Err(e) => Store::Failed {
                why: format!("{e:#}"),
                turn,
            },
        };
        *self.store() = store;
    }

    /// What the app shows. The engine fills in the rest.
    pub(crate) fn shown(&self) -> GoogleAccounts {
        let store = self.store();
        let account = store.connected().map(|connected| GoogleAccount {
            email: connected.account.email.clone(),
            signed_out: matches!(connected.access, Access::Ended),
        });
        let failure = match &*store {
            Store::Failed { why, .. } => Some(why.clone()),
            Store::Reading | Store::Read(_) => None,
        };
        GoogleAccounts {
            set_up: self.settings.client.is_some(),
            account,
            signing_in: false,
            failure,
        }
    }

    /// The address of the account the agents can use, if any.
    pub(crate) fn usable(&self) -> Result<Option<String>, NotRead> {
        if self.settings.client.is_none() {
            return Ok(None);
        }
        match &*self.store() {
            Store::Read(connected) => Ok(connected.as_ref().map(|c| c.account.email.clone())),
            Store::Reading | Store::Failed { .. } => Err(NotRead),
        }
    }

    /// Whether an agent asked for access before the secret store was read, since this was last asked. It
    /// may have given up on Google's servers by now: Hermes waits longer before each new try, and Pi
    /// makes none.
    pub(crate) fn was_asked_early(&self) -> bool {
        self.asked_early.swap(false, Ordering::Relaxed)
    }

    /// Starts a sign-in. `Err` says why there can be none, for the owner. The owner may have unlocked the
    /// secret store since it was read.
    pub(crate) async fn sign_in(&self) -> Result<SignIn> {
        let client = (self.settings.client.clone())
            .context("this copy of EVY has no Google client yet, so no account can be connected")?;
        self.load().await;
        if let Store::Failed { why, .. } = &*self.store() {
            bail!("EVY has nowhere safe to keep the sign-in: {why}");
        }
        SignIn::start(&self.settings, client).await
    }

    /// Waits until the owner is back from the page of `sign_in`, or until `stop`, and keeps the account
    /// before the browser says that it is connected. It takes the place of another one, of whose sign-in
    /// the answer says what became.
    pub(crate) async fn finish(
        &self,
        mut sign_in: SignIn,
        stop: &CancellationToken,
    ) -> Result<Revocation> {
        let limit = self.settings.timing.sign_in;
        let Code { code, done } = sign_in.wait(limit, stop).await?;
        let kept = self.keep(&sign_in, code).await;
        channel::answer(done, kept.is_ok());
        Ok(match kept? {
            Some(before) => self.end_at_google(before).await,
            None => Revocation::Ended,
        })
    }

    /// Returns the other account that was connected before.
    async fn keep(
        &self,
        sign_in: &SignIn,
        code: Result<String, String>,
    ) -> Result<Option<Account>> {
        let code = code.map_err(|why| {
            let why = clip(&why, self.settings.limits.reason_bytes);
            anyhow!("Google did not connect the account: {why}")
        })?;
        let (account, token) = sign_in.exchange(&self.http, &self.settings, code).await?;
        let _saving = self.saving.lock().await;
        self.secrets.write(serde_json::to_vec(&account)?).await?;
        let id = account.id.clone();
        let now = Store::Read(Some(Connected {
            account,
            access: Access::Token(token),
        }));
        Ok(match std::mem::replace(&mut *self.store(), now) {
            Store::Read(Some(before)) if before.account.id != id => Some(before.account),
            _ => None,
        })
    }

    /// Forgets the account, and then has Google end the sign-in. `Err`: EVY still has it.
    pub(crate) async fn disconnect(&self) -> Result<Revocation> {
        let account = {
            let _saving = self.saving.lock().await;
            let connected = self.store().connected().map(|c| c.account.clone());
            let Some(account) = connected else {
                return Ok(Revocation::Ended);
            };
            self.secrets.delete().await?;
            *self.store() = Store::Read(None);
            account
        };
        Ok(self.end_at_google(account).await)
    }

    async fn end_at_google(&self, account: Account) -> Revocation {
        let revoke = self.settings.endpoints.revoke.clone();
        let revoke = (self.http.post(revoke)).form(&[("token", &account.refresh_token)]);
        let why = match send(revoke, &self.settings).await {
            // It had ended before.
            Ok((_, answer)) if answer["error"] == "invalid_token" => return Revocation::Ended,
            Ok((status, _)) if status.is_success() => return Revocation::Ended,
            Ok(answer) => refusal(&answer, &self.settings),
            Err(e) => e.to_string(),
        };
        Revocation::StillAtGoogle {
            address: account.email,
            why,
        }
    }

    /// Reads the secret store for an agent, unless it was read. After a failure it is read once more in each
    /// task, `turn`: it may ask the owner each time.
    async fn read_for_agent(&self, turn: Option<u64>) {
        let failed_in = match &*self.store() {
            Store::Read(_) => return,
            Store::Reading => None,
            Store::Failed { turn, .. } => Some(*turn),
        };
        self.asked_early.store(true, Ordering::Relaxed);
        if failed_in.is_some_and(|last| turn.is_none() || last == turn) {
            return;
        }
        self.read_in(turn).await;
        if failed_in.is_some() && self.usable().is_ok() {
            self.changed();
        }
    }

    /// An access token for `account` that is good for a while, and not `refused`, which Google took no
    /// more. Google's word that the sign-in ended counts until the owner signs in again.
    async fn token(
        &self,
        account: Option<&str>,
        turn: Option<u64>,
        refused: Option<&str>,
    ) -> Result<String, NoToken> {
        let Some(client) = &self.settings.client else {
            return Err(NoToken::NotConnected);
        };
        let _renewing = self.renewing.lock().await;
        self.read_for_agent(turn).await;
        let account = match &*self.store() {
            Store::Reading | Store::Read(None) => return Err(NoToken::NotConnected),
            Store::Failed { why, .. } => return Err(NoToken::Failed(why.clone())),
            Store::Read(Some(connected)) if account != Some(&connected.account.email) => {
                return Err(NoToken::Another);
            }
            Store::Read(Some(Connected { account, access })) => {
                match access {
                    Access::Token(token)
                        if refused != Some(&*token.value)
                            && token.until
                                > Instant::now() + self.settings.timing.refresh_margin =>
                    {
                        return Ok(token.value.clone());
                    }
                    Access::Ended => return Err(NoToken::SignedOut),
                    Access::Token(_) | Access::None => {}
                }
                account.clone()
            }
        };
        let endpoint = self.settings.endpoints.token.clone();
        let renewal = self.http.post(endpoint).form(&[
            ("client_id", client.id.as_str()),
            ("client_secret", &client.secret),
            ("refresh_token", &account.refresh_token),
            ("grant_type", "refresh_token"),
        ]);
        let sent = send(renewal, &self.settings).await;
        let answer = sent.map_err(|e| NoToken::Failed(e.to_string()))?;
        let token = Token::of(&answer.1).filter(|_| answer.0.is_success());
        if token.is_none() && answer.1["error"] != "invalid_grant" {
            return Err(NoToken::NotRenewed(refusal(&answer, &self.settings)));
        }
        self.renewed(&account, token)
    }

    /// Keeps the new `token` of `account`, which another one may have replaced meanwhile. `None`: Google
    /// ended the sign-in.
    fn renewed(&self, account: &Account, token: Option<Token>) -> Result<String, NoToken> {
        let value = token.as_ref().map(|token| token.value.clone());
        let mut store = self.store();
        match &mut *store {
            Store::Read(Some(connected)) if connected.account == *account => {
                connected.access = token.map_or(Access::Ended, Access::Token);
            }
            _ => return Err(NoToken::NotConnected),
        }
        drop(store);
        if value.is_none() {
            self.changed();
        }
        value.ok_or(NoToken::SignedOut)
    }
}
