//! The accounts EVY can use: connecting and removing one, and running the account tools.
//!
//! Every call of a tool that touches an account's content was checked by the hook first
//! ([`super::approval`]). The runtime then calls the tool over MCP with a credential its commands can
//! read too, so a call runs only against one allowed check of the live turn, for the same tool and
//! arguments, and uses it up ([`Core::take_allowed`]).

use evy_contracts::accounts::AccountAction;
use evy_contracts::{Denial, denial, fill};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::accounts_state::{AccountsMsg, Asked, SigningIn};
use super::facts::contract::ToolRule;
use super::launched::CallState;
use super::messages_state::Saying;
use super::texts::TEXT;
use super::turn_state::{AbortOnDrop, TURN_GONE};
use super::{Core, TaskMsg};
use crate::api::Event;
use crate::channel;
use crate::config::Component;
use crate::tools::ToolRequest;
use crate::tools::google::call::Call;
use crate::tools::google::{Connected, Failure};

/// The subject of what EVY says about accounts.
const SUBJECT: &str = "accounts";

/// An allowed check that a call used up. One of EVY's own tools has none.
#[derive(Default)]
struct Taken {
    key: Option<String>,
    /// The version of the event it was allowed for.
    version: Option<String>,
}

impl Core {
    /// Reads the sign-ins off the loop: the system's secret store may ask me first.
    pub(super) fn load_accounts(&mut self) {
        let google = self.accounts.google.clone();
        self.spawn_task(
            async move {
                google.load().await;
                TaskMsg::Accounts(AccountsMsg::Changed)
            },
            |_| TaskMsg::Accounts(AccountsMsg::Changed),
        );
    }

    /// Opens Google's sign-in page, in place of one that is open. `asked` is the chat it was asked for in.
    pub(super) fn connect_google(&mut self, asked: Option<Asked>) {
        let op = self.next_op();
        let google = self.accounts.google.clone();
        let tasks = self.tasks_tx.clone();
        let signed_in = move |result| TaskMsg::Accounts(AccountsMsg::SignedIn { op, result });
        let task = self.spawn_task(
            async move {
                let connected = async {
                    let sign_in = google.sign_in().await?;
                    let page = sign_in.page.clone();
                    let ready = AccountsMsg::PageReady { op, page };
                    channel::tell(&tasks, TaskMsg::Accounts(ready));
                    google.finish(sign_in).await
                };
                signed_in(connected.await.map_err(|e| format!("{e:#}")))
            },
            move |panic| signed_in(Err(panic)),
        );
        self.accounts.failure = None;
        self.accounts.signing_in = Some(SigningIn {
            op,
            asked,
            _task: AbortOnDrop(task),
        });
    }

    pub(super) fn disconnect_google(&mut self, email: String) {
        let google = self.accounts.google.clone();
        let panicked = email.clone();
        self.accounts.failure = None;
        self.spawn_task(
            async move {
                let result = (google.disconnect(&email).await).map_err(|e| format!("{e:#}"));
                TaskMsg::Accounts(AccountsMsg::Removed { email, result })
            },
            |panic| {
                TaskMsg::Accounts(AccountsMsg::Removed {
                    email: panicked,
                    result: Err(panic),
                })
            },
        );
    }

    pub(super) fn on_accounts(&mut self, msg: AccountsMsg) {
        match msg {
            AccountsMsg::Changed => {}
            AccountsMsg::PageReady { op, page } => {
                let open = (self.accounts.signing_in.as_mut()).filter(|open| open.op == op);
                let Some(open) = open else {
                    return;
                };
                if let Some(reply) = open.asked.as_mut().and_then(|asked| asked.reply.take()) {
                    channel::answer(reply, Ok(json!({"status": TEXT.accounts.opened})));
                }
                self.emit(Event::OpenPage(page));
            }
            AccountsMsg::SignedIn { op, result } => {
                let ended = self.accounts.signing_in.take_if(|open| open.op == op);
                if let Some(ended) = ended {
                    self.signed_in(ended.asked, result);
                }
            }
            AccountsMsg::Removed { email, result } => match result {
                Ok(ended) => {
                    self.withdraw_account(&email);
                    let left = &TEXT.accounts.still_at_google;
                    self.accounts.failure =
                        (!ended).then(|| fill(left, &[("account", email.as_str())]));
                }
                Err(why) => self.accounts.failure = Some(why),
            },
            AccountsMsg::Unsure { key } => {
                let calls = self.launched.iter_mut().flat_map(|l| l.calls.iter_mut());
                for allowed in calls
                    .filter(|c| c.key == key)
                    .filter_map(|c| c.allowed.as_mut())
                {
                    allowed.unsure = true;
                }
            }
        }
    }

    fn signed_in(&mut self, asked: Option<Asked>, result: Result<Connected, String>) {
        let texts = &TEXT.accounts;
        let said = match result {
            Ok(Connected { email, new }) => {
                if new {
                    self.withdraw_account(&email);
                }
                self.log
                    .info(Component::Engine, "a Google account is connected");
                fill(&texts.connected, &[("account", email.as_str())])
            }
            Err(why) => {
                (self.log).warn(Component::Engine, format!("Google sign-in failed: {why}"));
                let said = fill(&texts.not_connected, &[("reason", why.as_str())]);
                self.accounts.failure = Some(said.clone());
                said
            }
        };
        match asked {
            // There was no page: the tool call still waits.
            Some(Asked {
                reply: Some(reply), ..
            }) => channel::answer(reply, Err(said)),
            Some(Asked { conversation, .. }) => {
                self.say(Saying::notice(conversation, SUBJECT.to_owned(), said));
            }
            None => {}
        }
    }

    /// Runs the account tool `action` for the live turn, off the loop.
    pub(super) fn on_account_request(&mut self, action: AccountAction, request: ToolRequest) {
        let ToolRequest {
            runtime,
            generation,
            arguments,
            reply,
            ..
        } = request;
        let live = self.closing.is_none();
        let turn = (self.turn.as_mut()).filter(|turn| live && turn.asks(runtime, generation));
        let Some(turn) = turn else {
            return channel::answer(reply, Err(TURN_GONE.to_owned()));
        };
        // A schedule tool's call after this one repeats nothing.
        turn.last_change = None;
        let scheduled = turn.scheduled.is_some();
        let conversation = turn.conversation_id.clone();
        let texts = &TEXT.accounts;
        if action == AccountAction::Connect {
            if scheduled {
                return channel::answer(reply, Err(texts.scheduled.clone()));
            }
            return self.connect_google(Some(Asked {
                conversation,
                reply: Some(reply),
            }));
        }
        let taken = if action.is_own() {
            Taken::default()
        } else {
            match self.take_allowed(action, &arguments) {
                Some(taken) => taken,
                None => return channel::answer(reply, Err(texts.unchecked.clone())),
            }
        };
        match Call::parse(action, &arguments) {
            Some(call) => self.run_call(call, taken, reply),
            None => channel::answer(reply, Err(denial(Denial::BadArguments.as_str()))),
        }
    }

    /// The allowed check of the live turn for `action` with exactly `arguments`, which is
    /// used up now.
    fn take_allowed(&mut self, action: AccountAction, arguments: &Value) -> Option<Taken> {
        self.live_calls().find_map(|call| {
            let allowed = call.allowed.as_mut()?;
            let detail = allowed.detail.as_ref()?;
            let this = matches!(allowed.rule, Some(ToolRule::Account { action: of, .. }) if *of == action)
                && allowed.state == CallState::Running
                && detail.arguments == *arguments;
            this.then(|| {
                let version = detail.version.clone();
                allowed.state = CallState::Served;
                Taken {
                    key: Some(call.key.clone()),
                    version,
                }
            })
        })
    }

    fn run_call(
        &mut self,
        call: Call,
        Taken { key, version }: Taken,
        reply: oneshot::Sender<Result<Value, String>>,
    ) {
        let google = self.accounts.google.clone();
        let tasks = self.tasks_tx.clone();
        self.spawn_task(
            async move {
                let result = google.call(&call, version.as_deref()).await;
                // The loop learns it before the runtime can report the call as failed.
                if let (Err(Failure { unsure: true, .. }), Some(key)) = (&result, key) {
                    let unsure = AccountsMsg::Unsure { key };
                    channel::tell(&tasks, TaskMsg::Accounts(unsure));
                }
                channel::answer(reply, result.map_err(|failure| failure.text));
                TaskMsg::Accounts(AccountsMsg::Changed)
            },
            |_| TaskMsg::Accounts(AccountsMsg::Changed),
        );
    }
}
