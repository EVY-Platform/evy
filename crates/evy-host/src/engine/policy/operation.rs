//! One intended operation as its adapter verified it: the facts about it and the turn it belongs
//! to. Nothing here decides: the labels, the grants and the rules are in [`super`].

use anyhow::{Result, anyhow, bail, ensure};
use evy_contracts::runtime_names::RuntimeKind;
use serde::{Deserialize, Serialize};

use crate::engine::policy::table::{Audience, EffectKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TaskSource {
    Interactive,
    /// A schedule started it: no owner instruction belongs to it.
    Scheduled,
}

/// How the operation reaches its target. [`super::assess`] never reads it;
/// [`super::decide_check`] has two rules by route (a scheduled command, a file change).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Route {
    Browser,
    File,
    Shell,
    Connector,
    Api,
}

impl Route {
    #[cfg(test)]
    pub(crate) const ALL: [Route; 5] = [
        Route::Browser,
        Route::File,
        Route::Shell,
        Route::Connector,
        Route::Api,
    ];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Visibility {
    /// Anyone can read it without signing in.
    Public,
    /// The owner's own: behind a sign-in or on the owner's device.
    Private,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Scope {
    Single,
    Bulk,
}

/// What the operation would do, as the adapter verified it: `{"type": "send"}`, or a payment
/// with its terms beside the type. A payment always states its terms and nothing else has any.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "EffectFacts")]
pub(crate) struct Effect {
    kind: EffectKind,
    terms: Option<Terms>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EffectFacts {
    #[serde(rename = "type")]
    kind: EffectKind,
    amount: Option<Amount>,
    currency: Option<String>,
    recurrence: Option<Recurrence>,
}

impl Effect {
    pub(crate) fn new(kind: EffectKind, terms: Option<Terms>) -> Result<Effect> {
        ensure!(
            (kind == EffectKind::Pay) == terms.is_some(),
            "a payment, and only a payment, states its terms"
        );
        Ok(Effect { kind, terms })
    }

    pub(crate) fn kind(&self) -> EffectKind {
        self.kind
    }

    /// The terms of a payment; `None` for every other effect.
    pub(crate) fn terms(&self) -> Option<&Terms> {
        self.terms.as_ref()
    }
}

impl TryFrom<EffectFacts> for Effect {
    type Error = anyhow::Error;

    fn try_from(facts: EffectFacts) -> Result<Effect> {
        let terms = match (facts.amount, facts.currency, facts.recurrence) {
            (Some(amount), Some(currency), Some(recurrence)) => Some(Terms {
                amount,
                currency,
                recurrence,
            }),
            (None, None, None) => None,
            _ => bail!("payment terms are an amount, a currency and a recurrence together"),
        };
        Effect::new(facts.kind, terms)
    }
}

/// The material terms of a payment. Any difference is a different payment.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Terms {
    pub amount: Amount,
    /// ISO 4217 code.
    pub currency: String,
    pub recurrence: Recurrence,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Recurrence {
    Once,
    Weekly,
    Monthly,
    Yearly,
}

/// A money amount as a plain decimal (`15` or `15.50`), compared exactly and never rounded.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct Amount {
    whole: u64,
    /// Digits after the point, without trailing zeros, so equal amounts compare equal.
    fraction: String,
}

impl Amount {
    pub(crate) fn parse(text: &str) -> Option<Amount> {
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        let text = text.trim();
        let (whole, fraction) = match text.split_once('.') {
            Some((whole, fraction)) if digits(fraction) => (whole, fraction),
            Some(_) => return None,
            None => (text, ""),
        };
        if !digits(whole) {
            return None;
        }
        Some(Amount {
            whole: whole.parse().ok()?,
            fraction: fraction.trim_end_matches('0').to_owned(),
        })
    }
}

impl TryFrom<String> for Amount {
    type Error = anyhow::Error;

    fn try_from(text: String) -> Result<Amount> {
        Amount::parse(&text).ok_or_else(|| anyhow!("an amount must be a plain decimal"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Place {
    /// The resource itself: nothing leaves it.
    SameResource,
    /// The owner's own device, storage or agreed private channel.
    Owner,
    /// Someone else: a recipient, a payee, another origin.
    External,
    Unknown,
}

/// The destination of an operation: `{"type": "owner"}`, or an external one with the identity
/// the adapter resolved for it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "DestinationFacts")]
pub(crate) struct Destination {
    place: Place,
    identity: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DestinationFacts {
    #[serde(rename = "type")]
    place: Place,
    identity: Option<String>,
}

impl Destination {
    pub(crate) fn new(place: Place, identity: Option<String>) -> Result<Destination> {
        let named = identity.as_deref().is_some_and(|i| !i.trim().is_empty());
        ensure!(
            (place == Place::External) == named && named == identity.is_some(),
            "an external destination, and only that, names who receives it"
        );
        Ok(Destination { place, identity })
    }

    pub(crate) fn place(&self) -> Place {
        self.place
    }

    /// Everyone who receives it, with `, ` between them.
    pub(crate) fn identity(&self) -> Option<&str> {
        self.identity.as_deref()
    }
}

impl TryFrom<DestinationFacts> for Destination {
    type Error = anyhow::Error;

    fn try_from(facts: DestinationFacts) -> Result<Destination> {
        Destination::new(facts.place, facts.identity)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Resource {
    /// What it is, from trusted metadata and never from its content or its name: a key of
    /// `resources` in the contract. `None` or an unlisted word means not established.
    pub nature: Option<String>,
    /// What the place holding it is, when that is verified (a banking folder, the workspace).
    pub container: Option<String>,
    pub visibility: Visibility,
    /// Canonical identity: the fully resolved path of a file, or a provider's stable id.
    pub document: Option<String>,
    /// The final verified host of a web or provider resource.
    pub domain: Option<String>,
    pub scope: Scope,
    /// Names the owner's request can call it by: those the integration itself vouches for (the
    /// service, the account's label) and, for a web page, its site and its title. A name only
    /// says which thing a request means, never what the thing is, so a model's description is
    /// never one.
    pub names: Vec<String>,
    /// For what is in an account.
    #[serde(default)]
    pub beside: Beside,
}

/// What tells a request about one of my accounts, or one service of it, from a request about another.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Beside {
    /// The addresses of my other accounts.
    pub accounts: Vec<String>,
    /// The words for the service this is in, such as "email".
    pub service: Vec<String>,
    /// The words only the other services go by.
    pub services: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Facts {
    pub route: Route,
    /// The stable id of the account or connection it runs under; `None` for local work.
    pub account: Option<String>,
    pub resource: Resource,
    pub effect: Effect,
    pub destination: Destination,
    pub audience: Audience,
    pub target_version: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TurnContext {
    pub owner: String,
    /// The executing host. Both runtimes on it share its grants.
    pub host: String,
    pub runtime: RuntimeKind,
    pub connection: u64,
    pub session: String,
    pub generation: u64,
    pub source: TaskSource,
}

/// One intended operation at one pre-execution boundary. Immutable: a changed recipient,
/// amount, account or payload is a new operation.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Operation {
    id: String,
    turn: TurnContext,
    facts: Facts,
    parameters: serde_json::Value,
    /// A file operation whose checked path is outside the workspace: audit only.
    outside: bool,
}

impl Operation {
    pub(crate) fn new(
        id: impl Into<String>,
        turn: TurnContext,
        facts: Facts,
        parameters: serde_json::Value,
    ) -> Result<Operation> {
        let id = id.into();
        ensure!(!id.trim().is_empty(), "an operation needs a host-issued id");
        ensure!(
            !turn.owner.trim().is_empty() && !turn.host.trim().is_empty(),
            "an operation needs a verified owner and host"
        );
        Ok(Operation {
            id,
            turn,
            facts,
            parameters,
            outside: false,
        })
    }

    pub(crate) fn located_outside(mut self, outside: bool) -> Operation {
        self.outside = outside;
        self
    }

    pub(crate) fn outside(&self) -> bool {
        self.outside
    }

    pub(crate) fn context(&self) -> &TurnContext {
        &self.turn
    }

    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    pub(crate) fn owner(&self) -> &str {
        &self.turn.owner
    }

    pub(crate) fn host(&self) -> &str {
        &self.turn.host
    }

    pub(crate) fn runtime(&self) -> RuntimeKind {
        self.turn.runtime
    }

    pub(crate) fn generation(&self) -> u64 {
        self.turn.generation
    }

    pub(crate) fn source(&self) -> TaskSource {
        self.turn.source
    }

    pub(crate) fn route(&self) -> Route {
        self.facts.route
    }

    pub(crate) fn facts(&self) -> &Facts {
        &self.facts
    }

    pub(crate) fn account(&self) -> Option<&str> {
        self.facts.account.as_deref()
    }

    pub(crate) fn resource(&self) -> &Resource {
        &self.facts.resource
    }

    pub(crate) fn effect(&self) -> &Effect {
        &self.facts.effect
    }

    pub(crate) fn destination(&self) -> &Destination {
        &self.facts.destination
    }

    pub(crate) fn audience(&self) -> Audience {
        self.facts.audience
    }

    /// The version of an existing file EVY read, when this operation would replace it.
    pub(crate) fn target_version(&self) -> Option<&str> {
        self.facts.target_version.as_deref()
    }

    /// The call's arguments as the model wrote them.
    pub(crate) fn parameters(&self) -> &serde_json::Value {
        &self.parameters
    }

    pub(crate) fn into_parameters(self) -> serde_json::Value {
        self.parameters
    }
}

/// Payloads, recipients and amounts stay out of logs and debug dumps.
impl std::fmt::Debug for Operation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Operation")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}
