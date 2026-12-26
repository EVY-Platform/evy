//! The owner's Google accounts, for the account tools of EVY's MCP server: signing in, keeping the
//! sign-ins in the system's secret store, and Gmail and Google Calendar over their REST APIs. Apple's
//! notes are read from Gmail and from the Notes app, and written through the app.
//!
//! Nothing here decides whether a call may run: the engine passes on only a call it allowed.

mod account;
mod calendar;
pub(crate) mod call;
mod gmail;
mod http;
pub(crate) mod keychain;
pub(crate) mod listed;
mod mime;
mod notes;
#[cfg(any(test, feature = "test-support"))]
pub(crate) mod scripts;
pub(crate) mod settings;
mod sign_in;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context as _, Result};
use evy_contracts::accounts::{GoogleAccount, GoogleAccounts};
use evy_contracts::fill;
use serde_json::{Value, json};
use tokio::time::Instant;

use self::account::{Account, Kept, Token};
use self::call::{Call, Holder};
pub(crate) use self::http::Failure;
use self::http::{Request, accepted, send};
use self::keychain::Secrets;
use self::listed::{Item, Key, Listed};
use self::settings::{GOOGLE, GoogleSettings};
use self::sign_in::{Code, SignIn};
use crate::channel;
use crate::text::head;

/// An account that a sign-in connected.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Connected {
    pub email: String,
    /// It was not connected under this address: what was allowed for the address before may have been
    /// for another account.
    pub new: bool,
}

enum Store {
    /// The secret store has not answered yet.
    Reading,
    Read(Vec<Account>),
    /// Why it cannot be used.
    Failed(String),
}

impl Store {
    /// None until they are read.
    fn accounts(&self) -> &[Account] {
        match self {
            Store::Read(accounts) => accounts,
            Store::Reading | Store::Failed(_) => &[],
        }
    }
}

struct State {
    store: Store,
    /// By [`Account::id`]. `None`: Google ended the sign-in.
    tokens: HashMap<String, Option<Token>>,
    listed: Listed,
}

pub(crate) struct Google {
    settings: GoogleSettings,
    http: reqwest::Client,
    secrets: Arc<dyn Secrets>,
    state: Mutex<State>,
    /// Held while the entry of the secret store is changed.
    saving: tokio::sync::Mutex<()>,
}

/// The work of one call on one account.
struct Session<'a> {
    google: &'a Google,
    account: Account,
    /// The version of the event the call was allowed for.
    version: Option<&'a str>,
    deadline: Instant,
}

/// The first part of a long text, and whether it is all of it.
fn cut(text: &str) -> (&str, bool) {
    let first = head(text, GOOGLE.limits.text_bytes);
    (first, first.len() == text.len())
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
            state: Mutex::new(State {
                store: Store::Reading,
                tokens: HashMap::new(),
                listed: Listed::default(),
            }),
            saving: tokio::sync::Mutex::new(()),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("google state lock")
    }

    /// Reads the sign-ins from the secret store. Until it ended, no account is connected.
    pub(crate) async fn load(&self) {
        let _saving = self.saving.lock().await;
        let read = async {
            let Some(secret) = self.secrets.read().await? else {
                return Ok(Vec::new());
            };
            let kept: Option<Kept> = serde_json::from_slice(&secret).ok();
            anyhow::Ok(kept.context("EVY cannot read its entry")?.accounts)
        };
        let store = match read.await {
            Ok(accounts) => Store::Read(accounts),
            Err(e) => Store::Failed(format!("{e:#}")),
        };
        self.state().store = store;
    }

    /// What the app shows. The engine fills in the rest.
    pub(crate) fn shown(&self) -> GoogleAccounts {
        let state = self.state();
        let accounts = (state.store.accounts().iter())
            .map(|account| GoogleAccount {
                email: account.email.clone(),
                signed_out: matches!(state.tokens.get(&account.id), Some(None)),
            })
            .collect();
        let failure = match &state.store {
            Store::Failed(why) => Some(why.clone()),
            Store::Reading | Store::Read(_) => None,
        };
        GoogleAccounts {
            set_up: self.settings.client.is_some(),
            accounts,
            signing_in: false,
            failure,
        }
    }

    pub(crate) fn connected(&self) -> Vec<String> {
        let state = self.state();
        (state.store.accounts().iter())
            .map(|account| account.email.clone())
            .collect()
    }

    fn account(&self, address: &str) -> Option<Account> {
        let state = self.state();
        (state.store.accounts().iter())
            .find(|account| account.email.eq_ignore_ascii_case(address.trim()))
            .cloned()
    }

    /// What a saved permission is about: the address of a connected account as Google writes it, or the
    /// Notes app's account. `None`: the account is not connected.
    pub(crate) fn holder(&self, holder: Holder<'_>) -> Option<String> {
        match holder {
            Holder::Google(address) => Some(self.account(address)?.email),
            Holder::NotesApp(name) => Some(self.notes_holder(name)),
        }
    }

    fn notes_holder(&self, name: &str) -> String {
        fill(&self.settings.notes_app.account, &[("name", name)])
    }

    pub(crate) fn listed(&self, key: &Key) -> Option<Item> {
        self.state().listed.get(key).cloned()
    }

    pub(crate) fn list(&self, key: Key, item: Item) {
        let max = GOOGLE.limits.listed;
        self.state().listed.add(key, item, max);
    }

    /// Starts a sign-in. `Err` says why there can be none, for the owner. The owner may have unlocked the
    /// secret store since it was read.
    pub(crate) async fn sign_in(&self) -> Result<SignIn> {
        let client = (self.settings.client.clone())
            .context("this copy of EVY has no Google client yet, so no account can be connected")?;
        let failed = matches!(self.state().store, Store::Failed(_));
        if failed {
            self.load().await;
        }
        if let Store::Failed(why) = &self.state().store {
            anyhow::bail!("EVY has nowhere safe to keep the sign-in: {why}");
        }
        SignIn::start(&self.settings, client).await
    }

    /// Waits until `sign_in` ended, and keeps its account before the browser says that it is connected.
    pub(crate) async fn finish(&self, mut sign_in: SignIn) -> Result<Connected> {
        let Code { code, done } = sign_in.wait(self.settings.timing.sign_in).await?;
        let connected = self.keep(&sign_in, code).await;
        channel::answer(done, connected.is_ok());
        connected
    }

    async fn keep(&self, sign_in: &SignIn, code: Result<String, String>) -> Result<Connected> {
        let code =
            code.map_err(|why| anyhow::anyhow!("Google did not connect the account: {why}"))?;
        let (account, token) = sign_in.exchange(&self.http, &self.settings, code).await?;
        let (id, email) = (account.id.clone(), account.email.clone());
        let new = self
            .change(|accounts| {
                let new = !(accounts.iter()).any(|kept| kept.email == email && kept.id == id);
                accounts.retain(|kept| kept.id != id && kept.email != email);
                accounts.push(account);
                new
            })
            .await?;
        let mut state = self.state();
        state.tokens.insert(id, Some(token));
        if new {
            state.listed.forget(&email);
        }
        Ok(Connected { email, new })
    }

    /// Changes what the secret store keeps, and then what EVY uses.
    async fn change<T>(&self, change: impl FnOnce(&mut Vec<Account>) -> T) -> Result<T> {
        let _saving = self.saving.lock().await;
        let mut accounts = match &self.state().store {
            Store::Read(accounts) => accounts.clone(),
            Store::Reading => anyhow::bail!("EVY is still reading its Google sign-ins"),
            Store::Failed(why) => anyhow::bail!("{why}"),
        };
        let changed = change(&mut accounts);
        let kept = Kept { accounts };
        self.secrets.write(serde_json::to_vec(&kept)?).await?;
        self.state().store = Store::Read(kept.accounts);
        Ok(changed)
    }

    /// Forgets the account, and then has Google end the sign-in. `Err`: EVY still has it. The answer is
    /// whether Google ended it too.
    pub(crate) async fn disconnect(&self, email: &str) -> Result<bool> {
        let Some(account) = self.account(email) else {
            return Ok(true);
        };
        self.change(|accounts| accounts.retain(|kept| kept.id != account.id))
            .await?;
        {
            let mut state = self.state();
            state.tokens.remove(&account.id);
            state.listed.forget(&account.email);
        }
        let revoke = Request::form(
            self.settings.endpoints.revoke.clone(),
            vec![("token", account.refresh_token)],
        );
        let deadline = Instant::now() + self.settings.timing.request;
        let answer = send(&self.http, &revoke, None, deadline).await;
        Ok(answer.is_ok_and(|(status, _)| status.is_success()))
    }

    /// Does what `call` says, to the `version` of the event it was allowed for. The engine asks for the
    /// sign-in itself.
    pub(crate) async fn call(&self, call: &Call, version: Option<&str>) -> Result<Value, Failure> {
        let on = |account: &str| self.session(account, version);
        match call {
            Call::Accounts => self.list_accounts(),
            Call::NotesAppAccounts => self.notes_app_accounts().await,
            Call::EmailSearch(call) => on(&call.account)?.email_search(call).await,
            Call::EmailRead(call) => on(&call.account)?.email_read(call).await,
            Call::EmailDraft(call) => on(&call.account)?.email_draft(call).await,
            Call::EmailSend(call) => on(&call.account)?.email_send(call).await,
            Call::EmailOrganize(call) => on(&call.account)?.email_organize(call).await,
            Call::EmailTrash(call) => on(&call.account)?.email_trash(call).await,
            Call::CalendarList(call) => on(&call.account)?.calendar_list().await,
            Call::CalendarEvents(call) => on(&call.account)?.calendar_events(call).await,
            Call::CalendarCreate(call) => on(&call.account)?.calendar_create(call).await,
            Call::CalendarUpdate(call) => on(&call.account)?.calendar_update(call).await,
            Call::CalendarDelete(call) => on(&call.account)?.calendar_delete(call).await,
            Call::CalendarRespond(call) => on(&call.account)?.calendar_respond(call).await,
            Call::NotesSearch(call) => on(&call.account)?.notes_search(call).await,
            Call::NotesRead(call) => on(&call.account)?.notes_read(call).await,
            Call::NotesAppFind(call) => self.notes_app_find(call).await,
            Call::NotesAppRead(call) => self.notes_app_read(call).await,
            Call::NotesCreate(call) => self.notes_create(call).await,
            Call::NotesAppend(call) => self.notes_append(call).await,
        }
    }

    fn session<'a>(
        &'a self,
        address: &str,
        version: Option<&'a str>,
    ) -> Result<Session<'a>, Failure> {
        let account = (self.account(address))
            .ok_or_else(|| Failure::new("This account is not connected to EVY."))?;
        Ok(Session {
            google: self,
            account,
            version,
            deadline: Instant::now() + self.settings.timing.request,
        })
    }

    fn list_accounts(&self) -> Result<Value, Failure> {
        let shown = self.shown();
        if let Some(why) = shown.failure {
            return Err(Failure::new(format!(
                "EVY cannot read its Google sign-ins: {why}"
            )));
        }
        Ok(json!({"accounts": shown.accounts, "can_connect": shown.set_up}))
    }

    /// A token for `account` that is good for a while. Google's word that the sign-in ended counts until
    /// the owner signs in again.
    async fn token(&self, account: &Account, deadline: Instant) -> Result<String, Failure> {
        let ended = || {
            let email = &account.email;
            Failure::new(format!(
                "Google ended the sign-in of {email}. The owner must connect it again: google_connect opens the page."
            ))
        };
        match self.state().tokens.get(&account.id) {
            Some(Some(token))
                if token.until > Instant::now() + self.settings.timing.refresh_margin =>
            {
                return Ok(token.value.clone());
            }
            Some(None) => return Err(ended()),
            _ => {}
        }
        let Some(client) = &self.settings.client else {
            return Err(Failure::new("This copy of EVY has no Google client."));
        };
        let refresh = Request::form(
            self.settings.endpoints.token.clone(),
            vec![
                ("client_id", client.id.clone()),
                ("client_secret", client.secret.clone()),
                ("refresh_token", account.refresh_token.clone()),
                ("grant_type", "refresh_token".to_owned()),
            ],
        );
        let (status, answer) = send(&self.http, &refresh, None, deadline).await?;
        if answer["error"] == "invalid_grant" {
            self.state().tokens.insert(account.id.clone(), None);
            return Err(ended());
        }
        let token = Token::of(&answer).filter(|_| status.is_success());
        let token = token.ok_or_else(|| Failure::new("Google did not renew the sign-in."))?;
        let value = token.value.clone();
        self.state().tokens.insert(account.id.clone(), Some(token));
        Ok(value)
    }
}

impl Session<'_> {
    /// Sends `request` for the account. One that Google refuses for its token did nothing, so it is sent
    /// once more with a new one.
    async fn send(&self, request: &Request) -> Result<Value, Failure> {
        let google = self.google;
        let token = google.token(&self.account, self.deadline).await?;
        let mut answer = send(&google.http, request, Some(&token), self.deadline).await?;
        if answer.0 == reqwest::StatusCode::UNAUTHORIZED {
            google.state().tokens.remove(&self.account.id);
            let token = google.token(&self.account, self.deadline).await?;
            answer = send(&google.http, request, Some(&token), self.deadline).await?;
        }
        accepted(answer)
    }

    /// Remembers an email, a note or a calendar of the account.
    fn list(&self, id: &str, item: Item) {
        self.google.list(Key::of(&self.account.email, id), item);
    }
}
