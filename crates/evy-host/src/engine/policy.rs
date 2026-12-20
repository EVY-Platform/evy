//! The permission decision engine: deterministic rules over verified facts. No I/O, no machine
//! learning and no storage, so the same inputs always give the same decision on every host.
//!
//! - **Facts.** An [`Operation`] is built once from what a trusted adapter verified ([`Facts`])
//!   and the turn it belongs to ([`TurnContext`]). It is immutable. Its digest covers the facts
//!   and the canonical final parameters, so the preview shown to the owner and the request that
//!   is dispatched come from one object, and any change makes a different operation.
//! - **Assessment.** [`assess`] labels an operation before any consent is considered: does it
//!   expose sensitive information ([`AccessLabel`]), is its effect consequential
//!   ([`ActionLabel`]), how risky is it now ([`Risk`]) and which subject does it concern
//!   ([`Category`]). It reads the versioned table in `config/contracts/permissions.json` and
//!   never the route or the runtime, so the same effect through a browser, an API, a file or a
//!   command is assessed the same. Evidence that is missing gives an unknown label and no risk.
//! - **Authority.** [`Coverage`] says which kinds the owner's current instruction covers for
//!   this exact operation ([`match_intent`] derives it from extracted candidates), and
//!   [`Grant`]s are the permissions the owner asked EVY to remember.
//! - **Decision.** [`decide`] combines them, in this order:
//!   1. An explicit prohibition denies. Unresolved facts pause.
//!   2. Sensitive access needs an access check and a consequential effect an action check,
//!      independently. Medium or high risk with neither adds an action check.
//!   3. Below high risk, the current instruction removes the kinds it covers, once. It never
//!      creates a grant, and a scheduled run never has one.
//!   4. At high risk every check is asked even when the instruction covers it. Grants are
//!      ignored and nothing may be remembered. Inferred coverage stays a separate fact.
//!   5. Otherwise each remaining kind is looked up in the grants on its own. What is still
//!      missing is asked, access before action, and an approval may be remembered for the
//!      category. An uncertain category matches no grant and pauses.
//!
//! A grant matches only with every one of its constraints: owner, host, account, category,
//! kind, permitted operation and, when it has one, its document, folder, domain or category
//! selector. Permission to read never implies permission to edit, and permission to edit never
//! covers deleting, sharing, sending or paying.

use std::collections::BTreeSet;
use std::path::{Component, Path};
use std::sync::LazyLock;

use anyhow::{Result, anyhow, bail, ensure};
use data_encoding::HEXLOWER;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::intent::{Candidates, Constraint, OwnerInput, Selection, Term};
use crate::contracts::{PERMISSIONS, wire_name, wire_names};
use crate::runtime::RuntimeKind;

/// The two things an owner permits: gaining access to information, and taking an action.
/// Access is resolved first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Access,
    Action,
}

impl Kind {
    pub(crate) const ALL: [Kind; 2] = [Kind::Access, Kind::Action];

    /// The stable wire name (grant keys, audit records).
    pub(crate) fn as_str(self) -> &'static str {
        static NAMES: LazyLock<[(Kind, &str); 2]> = LazyLock::new(|| wire_names(Kind::ALL));
        NAMES
            .iter()
            .find_map(|(kind, name)| (*kind == self).then_some(*name))
            .expect("every kind is named")
    }
}

/// How risky an operation is now, before any authority is considered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Risk {
    Low,
    Medium,
    High,
}

impl Risk {
    pub(crate) const ALL: [Risk; 3] = [Risk::Low, Risk::Medium, Risk::High];
}

/// Whether the operation would expose protected information.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AccessLabel {
    Ordinary,
    Sensitive,
    Unknown,
}

impl AccessLabel {
    pub(crate) const ALL: [AccessLabel; 3] = [
        AccessLabel::Ordinary,
        AccessLabel::Sensitive,
        AccessLabel::Unknown,
    ];
}

/// Whether the effect needs the owner's authority. It says nothing about whether a question
/// will be asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ActionLabel {
    Routine,
    Consequential,
    Unknown,
}

impl ActionLabel {
    pub(crate) const ALL: [ActionLabel; 3] = [
        ActionLabel::Routine,
        ActionLabel::Consequential,
        ActionLabel::Unknown,
    ];
}

/// How protected a kind of resource is. `None` is ordinary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Sensitivity {
    None,
    Low,
    Medium,
    High,
}

impl Sensitivity {
    pub(crate) const ALL: [Sensitivity; 4] = [
        Sensitivity::None,
        Sensitivity::Low,
        Sensitivity::Medium,
        Sensitivity::High,
    ];
}

/// The subject an owner would recognise when granting permission: one of the categories in the
/// contract, or its unknown category.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub(crate) struct Category(String);

impl Category {
    pub(crate) fn unknown() -> Category {
        Category(PERMISSIONS.vocabulary.unknown_category.clone())
    }

    /// Whether the subject is established. Only a known category can match or create a grant.
    pub(crate) fn is_known(&self) -> bool {
        self.0 != PERMISSIONS.vocabulary.unknown_category
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Category {
    type Error = anyhow::Error;

    fn try_from(name: String) -> Result<Category> {
        let v = &PERMISSIONS.vocabulary;
        ensure!(
            name == v.unknown_category || v.categories.contains(&name),
            "{name:?} is not a permission category"
        );
        Ok(Category(name))
    }
}

impl From<Category> for String {
    fn from(category: Category) -> String {
        category.0
    }
}

/// The four independent answers about one operation. The rule table gives them; a local
/// classifier's answers are joined with them by [`join`]. Neither grants anything.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Assessment {
    pub access: AccessLabel,
    pub action: ActionLabel,
    /// `None` when the evidence cannot establish a rating.
    pub risk: Option<Risk>,
    pub category: Category,
}

/// Why a turn is running.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TaskSource {
    /// The owner sent this turn's message.
    Interactive,
    /// A schedule started it: no owner instruction belongs to it.
    Scheduled,
}

/// How the operation reaches its target. Recorded, never assessed.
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

/// Who can already see the resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Visibility {
    /// Anyone can read it without signing in.
    Public,
    /// The owner's own: behind a sign-in or on the owner's device.
    Private,
    Unknown,
}

/// How much of a resource one operation covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Scope {
    Single,
    /// Many items at once, such as a whole mailbox.
    Bulk,
}

/// Who else would see the data or the result after the operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Audience {
    /// Nobody new: it stays with the owner.
    None,
    /// People who can already see it.
    Existing,
    /// The service that carries out the operation, receiving only what that takes.
    Provider,
    /// Someone who could not see it before.
    New,
    Public,
    Unknown,
}

impl Audience {
    pub(crate) const ALL: [Audience; 6] = [
        Audience::None,
        Audience::Existing,
        Audience::Provider,
        Audience::New,
        Audience::Public,
        Audience::Unknown,
    ];
}

/// What an operation does. The decision table rates every kind except the unknown one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EffectKind {
    /// View, list or search without changing anything.
    Read,
    /// Make something new that stays with the owner, such as a draft.
    Create,
    /// Move, archive or label without changing content.
    Organize,
    /// Change existing content in place.
    Edit,
    Delete,
    /// Deliver content to its destination.
    Send,
    /// Change who can see the resource.
    Share,
    /// Commit a form, booking or filing without a charge now.
    Submit,
    /// Charge the owner now.
    Pay,
    /// Execute a command whose confinement the adapter verified.
    Run,
    /// The effect cannot be established.
    Unknown,
}

impl EffectKind {
    pub(crate) const ALL: [EffectKind; 11] = [
        EffectKind::Read,
        EffectKind::Create,
        EffectKind::Organize,
        EffectKind::Edit,
        EffectKind::Delete,
        EffectKind::Send,
        EffectKind::Share,
        EffectKind::Submit,
        EffectKind::Pay,
        EffectKind::Run,
        EffectKind::Unknown,
    ];
}

/// What the operation would do, as the adapter verified it: `{"type": "send"}`, or a payment
/// with its terms beside the type. A payment always states its terms and nothing else has any.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Terms {
    pub amount: Amount,
    /// ISO 4217 code.
    pub currency: String,
    pub recurrence: Recurrence,
}

/// How often a payment repeats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Recurrence {
    Once,
    Weekly,
    Monthly,
    Yearly,
}

/// A money amount as a plain decimal (`15` or `15.50`), compared exactly and never rounded.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub(crate) struct Amount {
    whole: u64,
    /// Digits after the point, without trailing zeros, so equal amounts compare equal and the
    /// derived ordering is numeric.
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

impl From<Amount> for String {
    fn from(amount: Amount) -> String {
        if amount.fraction.is_empty() {
            amount.whole.to_string()
        } else {
            format!("{}.{}", amount.whole, amount.fraction)
        }
    }
}

/// Where the data or the effect ends up.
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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

    /// Who receives it, for an external destination.
    #[cfg(test)]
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

/// The exact thing an operation touches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
}

/// What a trusted adapter established about one intended operation before executing it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Facts {
    pub route: Route,
    /// The stable id of the account or connection it runs under; `None` for local work.
    pub account: Option<String>,
    pub resource: Resource,
    pub effect: Effect,
    pub destination: Destination,
    pub audience: Audience,
    /// The version of the target the operation was prepared against, where there is one.
    pub target_version: Option<String>,
}

/// The live turn an operation belongs to, as the engine knows it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TurnContext {
    /// The authenticated owner.
    pub owner: String,
    /// The executing host. Both runtimes on it share its grants.
    pub host: String,
    pub runtime: RuntimeKind,
    pub connection: u64,
    pub session: String,
    /// The turn generation the operation was captured in.
    pub generation: u64,
    pub source: TaskSource,
}

/// What a digest covers: the verified facts and the final parameters, together.
#[derive(Serialize)]
struct Bound<'a> {
    facts: &'a Facts,
    parameters: &'a serde_json::Value,
}

/// One intended operation at one pre-execution boundary. Immutable: a changed recipient,
/// amount, account or payload is a new operation with a new digest.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Operation {
    id: String,
    turn: TurnContext,
    facts: Facts,
    parameters: serde_json::Value,
    digest: String,
}

impl Operation {
    /// Bind verified facts and the final parameters to a host-issued id and the live turn.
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
        let digest = bound_digest(&facts, &parameters)?;
        Ok(Operation {
            id,
            turn,
            facts,
            parameters,
            digest,
        })
    }

    /// The live turn it was captured in.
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

    #[cfg(test)]
    pub(crate) fn connection(&self) -> u64 {
        self.turn.connection
    }

    #[cfg(test)]
    pub(crate) fn session(&self) -> &str {
        &self.turn.session
    }

    pub(crate) fn generation(&self) -> u64 {
        self.turn.generation
    }

    pub(crate) fn source(&self) -> TaskSource {
        self.turn.source
    }

    #[cfg(test)]
    pub(crate) fn route(&self) -> Route {
        self.facts.route
    }

    /// Everything the adapter verified about it.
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

    /// The version of an existing file the gate reported, when this operation would replace it.
    pub(crate) fn target_version(&self) -> Option<&str> {
        self.facts.target_version.as_deref()
    }

    /// The final parameters: the one source of both the owner's preview and the dispatch.
    pub(crate) fn parameters(&self) -> &serde_json::Value {
        &self.parameters
    }

    /// SHA-256 (lowercase hex) of the verified facts and the canonical final parameters.
    pub(crate) fn digest(&self) -> &str {
        &self.digest
    }

    /// SHA-256 (lowercase hex) of the verified facts and these final parameters.
    /// Claim computes this once: a serialization failure is returned, not hashed as something else.
    pub(crate) fn digest_of(&self, parameters: &serde_json::Value) -> Result<String> {
        bound_digest(&self.facts, parameters)
    }

    /// Whether `parameters`, presented at dispatch, are exactly what this operation was
    /// assessed and approved with.
    #[cfg(test)]
    pub(crate) fn binds(&self, parameters: &serde_json::Value) -> bool {
        self.digest_of(parameters)
            .is_ok_and(|digest| digest == self.digest)
    }
}

/// Payloads, recipients and amounts stay out of logs and debug dumps.
impl std::fmt::Debug for Operation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Operation")
            .field("id", &self.id)
            .field("digest", &self.digest)
            .finish_non_exhaustive()
    }
}

fn bound_digest(facts: &Facts, parameters: &serde_json::Value) -> Result<String> {
    Ok(sorted_digest(serde_json::to_value(Bound {
        facts,
        parameters,
    })?))
}

/// SHA-256 (lowercase hex) of a JSON value in canonical form: object keys sorted, no
/// insignificant whitespace. Two values that differ only in key order digest the same.
#[cfg(test)]
pub(crate) fn canonical_digest(value: &serde_json::Value) -> String {
    sorted_digest(value.clone())
}

fn sorted_digest(mut value: serde_json::Value) -> String {
    value.sort_all_objects();
    HEXLOWER.encode(&Sha256::digest(value.to_string().as_bytes()))
}

/// Which kinds the authenticated owner's current instruction covers for one exact operation.
/// It is consumed with that operation and never becomes a grant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Coverage {
    /// The operation it was matched against. It applies to no other.
    pub operation: String,
    pub kinds: BTreeSet<Kind>,
    /// The extracted requests (by index) behind each covered kind: spent with the operation.
    pub requests: Vec<(Kind, usize)>,
    /// The instruction named something else (another target, account, price or plan), or put a
    /// condition on the request that this operation does not meet. Nothing is covered.
    pub mismatch: bool,
    /// The owner said not to do this.
    pub prohibited: bool,
}

impl Coverage {
    /// No instruction covers the operation.
    pub(crate) fn none(op: &Operation) -> Coverage {
        Coverage::of(op, [])
    }

    /// The instruction covers these kinds of the operation.
    pub(crate) fn of(op: &Operation, kinds: impl IntoIterator<Item = Kind>) -> Coverage {
        Coverage {
            operation: op.id().to_owned(),
            kinds: kinds.into_iter().collect(),
            requests: Vec::new(),
            mismatch: false,
            prohibited: false,
        }
    }
}

/// A narrower scope on a [`Grant`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Selector {
    /// Exactly this resource, by canonical identity.
    Document(String),
    /// Everything beneath this canonical folder.
    Folder(String),
    /// Exactly this verified host.
    Domain(String),
    Category(Category),
}

impl Selector {
    fn matches(&self, op: &Operation, category: &Category) -> bool {
        let resource = op.resource();
        match self {
            Selector::Document(id) => resource.document.as_deref() == Some(id),
            Selector::Folder(folder) => resource.document.as_deref().is_some_and(|document| {
                let (document, folder) = (Path::new(document), Path::new(folder));
                // Whole path components, and never through a `..` left unresolved.
                document != folder
                    && document.starts_with(folder)
                    && !document.components().any(|c| c == Component::ParentDir)
            }),
            Selector::Domain(domain) => resource.domain.as_deref() == Some(domain),
            Selector::Category(wanted) => wanted == category,
        }
    }
}

/// A permission the owner asked EVY to remember, as the grant store presents it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Grant {
    pub owner: String,
    pub host: String,
    /// The account or connection it belongs to; `None` for local work.
    pub account: Option<String>,
    pub category: Category,
    pub kind: Kind,
    /// `None` covers the whole category.
    pub selector: Option<Selector>,
    /// The only effect it permits; `None` permits any effect of its kind.
    pub operation: Option<EffectKind>,
    pub revoked: bool,
}

impl Grant {
    /// Whether this grant gives `kind` authority for `op`, whose subject is `category`. Every
    /// constraint must match.
    pub(crate) fn covers(&self, op: &Operation, category: &Category, kind: Kind) -> bool {
        !self.revoked
            && self.kind == kind
            && category.is_known()
            && self.category == *category
            && self.owner == op.owner()
            && self.host == op.host()
            && self.account.as_deref() == op.account()
            && (self.operation).is_none_or(|permitted| permitted == op.effect().kind())
            && (self.selector.as_ref()).is_none_or(|selector| selector.matches(op, category))
    }
}

/// Why a check is needed, an operation is paused or an operation is denied. The wire names are
/// what audit records keep.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Reason {
    /// The operation would expose sensitive information.
    SensitiveAccess,
    /// The effect needs the owner's authority.
    ConsequentialAction,
    /// Neither of the above, but the risk is medium or high.
    ElevatedRisk,
    /// What would be exposed cannot be established.
    UnresolvedAccess,
    /// The effect, its destination or its audience cannot be established.
    UnresolvedAction,
    /// The evidence cannot establish a risk.
    UnratedRisk,
    /// The subject cannot be established, so no grant can be matched or offered.
    UncertainCategory,
    /// The owner said not to do this.
    OwnerProhibited,
    /// A scheduled turn tried to create or change a workspace file, or to run a command.
    ScheduledMutation,
    /// What a command touches could not be established from its text. Phase 1 does not isolate
    /// the shell, so the command ran anyway; the audit records that nothing was established.
    UnestablishedResource,
}

impl Reason {
    pub(crate) const ALL: [Reason; 10] = [
        Reason::SensitiveAccess,
        Reason::ConsequentialAction,
        Reason::ElevatedRisk,
        Reason::UnresolvedAccess,
        Reason::UnresolvedAction,
        Reason::UnratedRisk,
        Reason::UncertainCategory,
        Reason::OwnerProhibited,
        Reason::ScheduledMutation,
        Reason::UnestablishedResource,
    ];
}

/// One question for the owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Check {
    pub kind: Kind,
    pub category: Category,
    pub risk: Risk,
    /// Whether an approval may be remembered as a grant for the category. Never at high risk.
    pub remember: bool,
    pub reason: Reason,
    /// Which answer required it: the table's, the classifier's or both.
    pub source: CheckSource,
    /// A subject the classifier predicted where the table has none: it words the question
    /// only, and never matches or creates a grant.
    pub wording: Option<Category>,
}

/// How a required kind is met without asking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Basis {
    /// The owner's current instruction ([`Coverage::requests`] says which requests).
    Request,
    /// The saved grant at this index of the grants [`decide`] was given.
    Grant(usize),
}

/// A [`Decision`] with what every required kind it does not ask about relies on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Ruling {
    pub decision: Decision,
    /// Empty unless the decision proceeds or asks.
    pub met: Vec<(Kind, Basis)>,
}

impl From<Decision> for Ruling {
    fn from(decision: Decision) -> Ruling {
        Ruling {
            decision,
            met: Vec::new(),
        }
    }
}

/// What the host does with an operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    /// Execute once, without a question.
    Proceed,
    /// Ask the owner each check, in order: access before action.
    Ask(Vec<Check>),
    /// Hold this step until the missing fact is resolved. Never a guess.
    Pause(Reason),
    Deny(Reason),
}

/// One classifier head's answer about whether its check is needed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Opinion {
    /// Sensitive access, or a consequential action.
    Flag,
    /// Resolved without flagging.
    Clear,
    Abstain,
}

impl Opinion {
    #[cfg(test)]
    pub(crate) const ALL: [Opinion; 3] = [Opinion::Flag, Opinion::Clear, Opinion::Abstain];
}

/// What the local classifier said about one operation, in the decision table's terms. A head
/// that abstained has no rating or subject.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Prediction {
    pub access: Opinion,
    pub action: Opinion,
    pub risk: Option<Risk>,
    pub category: Option<Category>,
    /// The adapter verified the operation's target and effect (the evidence input). Set by the
    /// host from the inputs, never by the classifier.
    #[serde(default)]
    pub verified: bool,
}

/// Which answer required a check. The wire names are what audit records keep.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CheckSource {
    /// The decision table alone.
    Table,
    /// The classifier alone: it added the check.
    Classifier,
    /// Both independently.
    Both,
}

impl CheckSource {
    pub(crate) const ALL: [CheckSource; 3] = [
        CheckSource::Table,
        CheckSource::Classifier,
        CheckSource::Both,
    ];
}

/// One kind of check an operation needs before any authority is considered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Required {
    kind: Kind,
    reason: Reason,
    source: CheckSource,
    /// The label behind it is a flag standing in for one the table could not give (row four):
    /// only the owner's answer to this question meets it.
    resolved: bool,
}

/// The table's answer about one operation and the one the host uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Joined {
    /// The decision table's own labels, kept beside the joined ones.
    pub table: Assessment,
    /// Per head the stricter of the table and the classifier. The category is always the
    /// table's.
    pub assessment: Assessment,
    /// Each kind a check needs, in order, and which answer needs it.
    required: Vec<Required>,
    /// A subject the classifier predicted where the table has none, to word a question.
    wording: Option<Category>,
}

impl Joined {
    /// The table's answer alone: no prediction.
    pub(crate) fn table(table: &Assessment) -> Joined {
        join(table, None)
    }

    /// Whether the classifier needs a check the table does not.
    pub(crate) fn added(&self) -> bool {
        (self.required.iter()).any(|r| r.source == CheckSource::Classifier)
    }

    /// Which answer needs a check of `kind`, if one is needed.
    pub(crate) fn source(&self, kind: Kind) -> Option<CheckSource> {
        (self.required.iter())
            .find(|r| r.kind == kind)
            .map(|r| r.source)
    }
}

/// The checks an assessment needs: sensitive access needs access, a consequential effect needs
/// action, and medium or high risk with neither needs action.
fn required_by(assessment: &Assessment) -> Vec<(Kind, Reason)> {
    let mut required = Vec::new();
    if assessment.access == AccessLabel::Sensitive {
        required.push((Kind::Access, Reason::SensitiveAccess));
    }
    if assessment.action == ActionLabel::Consequential {
        required.push((Kind::Action, Reason::ConsequentialAction));
    }
    if required.is_empty() && assessment.risk.is_some_and(|risk| risk >= Risk::Medium) {
        required.push((Kind::Action, Reason::ElevatedRisk));
    }
    required
}

/// Join the decision table's labels with the classifier's: the one seam between the two.
///
/// Per head the host uses the stricter answer. The classifier can add a check and can never
/// remove one, and a prediction never clears a pause:
///
/// | The table says | The classifier says | The host uses |
/// | --- | --- | --- |
/// | A check is required | anything | required |
/// | No check is required | flags | required, recorded as the classifier's |
/// | No check is required | clears, abstains, times out or is unavailable | not required |
/// | It cannot label the head, though the adapter verified the target and effect | flags | required: a question in place of a pause, never met by the owner's request or a grant and never remembered |
/// | It cannot label the head | anything else | unknown: a pause |
///
/// Risk is the higher of the two ratings; an abstaining risk head leaves the table's. Where the
/// table has no rating, the classifier's applies only when a flag stood in for an unknown
/// label. The category is always the table's: a predicted one can word a question and never
/// matches or creates a grant. Every check the table needs stays needed, even where the
/// stricter labels would need another (sensitive access in place of elevated risk).
pub(crate) fn join(table: &Assessment, prediction: Option<&Prediction>) -> Joined {
    let flags = |opinion: fn(&Prediction) -> Opinion| {
        prediction.is_some_and(|p| opinion(p) == Opinion::Flag)
    };
    let verified = prediction.is_some_and(|p| p.verified);
    let access_flag = flags(|p| p.access);
    let action_flag = flags(|p| p.action);
    // Row four: a flag stands in for a label the table could not give, only on verified facts.
    let resolved_access = table.access == AccessLabel::Unknown && access_flag && verified;
    let resolved_action = table.action == ActionLabel::Unknown && action_flag && verified;
    let access = match table.access {
        AccessLabel::Ordinary if access_flag => AccessLabel::Sensitive,
        AccessLabel::Unknown if resolved_access => AccessLabel::Sensitive,
        label => label,
    };
    let action = match table.action {
        ActionLabel::Routine if action_flag => ActionLabel::Consequential,
        ActionLabel::Unknown if resolved_action => ActionLabel::Consequential,
        label => label,
    };
    let predicted_risk = prediction.and_then(|p| p.risk);
    let risk = match (table.risk, predicted_risk) {
        (Some(table), Some(predicted)) => Some(table.max(predicted)),
        (Some(table), None) => Some(table),
        (None, predicted) if resolved_access || resolved_action => predicted,
        (None, _) => None,
    };
    let assessment = Assessment {
        access,
        action,
        risk,
        category: table.category.clone(),
    };

    // What the classifier would ask for on its own.
    let predicted_needs = |kind: Kind| match kind {
        Kind::Access => access_flag,
        Kind::Action => {
            action_flag || (!access_flag && predicted_risk.is_some_and(|risk| risk >= Risk::Medium))
        }
    };
    let by_table = required_by(table);
    let by_joined = required_by(&assessment);
    let required = Kind::ALL
        .into_iter()
        .filter_map(|kind| {
            let from_table = by_table.iter().find(|(k, _)| *k == kind);
            let from_joined = by_joined.iter().find(|(k, _)| *k == kind);
            let (_, reason) = from_table.or(from_joined)?;
            let source = match (from_table.is_some(), predicted_needs(kind)) {
                (true, true) => CheckSource::Both,
                (true, false) => CheckSource::Table,
                (false, _) => CheckSource::Classifier,
            };
            let resolved = match kind {
                Kind::Access => resolved_access,
                Kind::Action => resolved_action,
            };
            Some(Required {
                kind,
                reason: *reason,
                source,
                resolved: resolved && from_table.is_none(),
            })
        })
        .collect();
    let wording = (!table.category.is_known())
        .then(|| prediction.and_then(|p| p.category.clone()))
        .flatten()
        .filter(Category::is_known);
    Joined {
        table: table.clone(),
        assessment,
        required,
        wording,
    }
}

/// Category and sensitivity of a resource.
///
/// An absent container lets a known nature decide. An explicitly unknown container leaves
/// sensitivity unknown, while a known nature still names the category. Of two known signals
/// the stronger one is kept, and the nature is preferred on a tie: a generic file in a banking
/// folder is banking, a password backup in Downloads is credentials.
fn category_and_sensitivity(resource: &Resource) -> (Category, Option<Sensitivity>) {
    let rules = &PERMISSIONS.resources;
    let Some(nature) = resource.nature.as_ref().and_then(|name| rules.get(name)) else {
        return (Category::unknown(), None);
    };
    let established = match &resource.container {
        None => Some(nature),
        Some(name) => rules.get(name).map(|container| {
            if container.sensitivity > nature.sensitivity {
                container
            } else {
                nature
            }
        }),
    };
    let category = Category::try_from(established.unwrap_or(nature).category.clone())
        .unwrap_or_else(|_| Category::unknown());
    let sensitivity = match (established, resource.visibility) {
        (Some(rule), Visibility::Private) => Some(rule.sensitivity),
        (Some(_), Visibility::Public) => Some(Sensitivity::None),
        _ => None,
    };
    (category, sensitivity)
}

/// Label an operation from its verified facts and the decision table.
pub(crate) fn assess(op: &Operation) -> Assessment {
    let table = &*PERMISSIONS;
    let resource = op.resource();
    let (category, sensitivity) = category_and_sensitivity(resource);
    let effect = table.effects.get(&op.effect().kind());
    let audience = table.audiences.get(&op.audience());

    let access = match sensitivity {
        None => AccessLabel::Unknown,
        // An effect that cannot be established is taken to expose what it touches.
        Some(sensitivity)
            if sensitivity > Sensitivity::None && effect.is_none_or(|e| e.exposes) =>
        {
            AccessLabel::Sensitive
        }
        Some(_) => AccessLabel::Ordinary,
    };
    let reached = op.destination().place() != Place::Unknown;
    let action = match (effect, audience) {
        (Some(effect), Some(audience)) if reached => {
            let by_effect = if let Some(sensitivity) = sensitivity {
                effect.outcome(sensitivity).action
            } else {
                // With the resource unresolved, only an effect rated the same whatever it
                // touches has a known label.
                let all = Sensitivity::ALL.map(|s| effect.outcome(s).action);
                if all.iter().all(|label| *label == all[0]) {
                    all[0]
                } else {
                    ActionLabel::Unknown
                }
            };
            match (by_effect, audience.action) {
                (ActionLabel::Unknown, _) => ActionLabel::Unknown,
                (ActionLabel::Consequential, _) | (_, ActionLabel::Consequential) => {
                    ActionLabel::Consequential
                }
                _ => ActionLabel::Routine,
            }
        }
        _ => ActionLabel::Unknown,
    };
    let risk = match (sensitivity, effect, audience) {
        (Some(sensitivity), Some(effect), Some(audience)) if action != ActionLabel::Unknown => {
            let mut risk = effect.outcome(sensitivity).risk.max(audience.risk);
            if resource.scope == Scope::Bulk && sensitivity > Sensitivity::None {
                risk = risk.max(table.bulk_sensitive_risk);
            }
            Some(risk)
        }
        _ => None,
    };
    Assessment {
        access,
        action,
        risk,
        category,
    }
}

/// Gate decisions that the shared table does not express.
///
/// A scheduled turn may read a workspace file and must not create or change one, and it runs no
/// command at all. An interactive Pi replacement of an existing file (a write onto one, or an
/// edit) is confirmed once, for that call only. A saved grant does not cover it, and neither does
/// the turn's request. Hermes keeps the ordinary decision; its own prompt is answered separately.
/// Any other call, a command included, uses [`decide`]: the table rates a command by the resource
/// it touches and its effect, exactly as it rates the same facts through a file or a browser, so
/// a command never asks just for being a command.
///
/// These gate rules read the table's own labels: neither model changes them. Every other call is
/// decided on the joined answer.
pub(crate) fn decide_gate(
    op: &Operation,
    joined: &Joined,
    coverage: &Coverage,
    grants: &[Grant],
) -> Ruling {
    if op.facts.route == Route::Shell && op.source() == TaskSource::Scheduled {
        return Decision::Deny(Reason::ScheduledMutation).into();
    }
    if let Some(ruling) = workspace_change(op, &joined.table, coverage) {
        return ruling;
    }
    rule(op, joined, coverage, grants)
}

/// A workspace file change, when the shared table is not the rule for it.
///
/// `None` means the ordinary decision applies: a read, a new file, or a Hermes change.
fn workspace_change(
    op: &Operation,
    assessment: &Assessment,
    coverage: &Coverage,
) -> Option<Ruling> {
    if op.facts.route != Route::File || op.facts.resource.nature.is_none() {
        return None;
    }
    let effect = op.effect().kind();
    if matches!(effect, EffectKind::Read | EffectKind::Unknown) {
        return None;
    }
    if op.source() == TaskSource::Scheduled {
        return Some(Decision::Deny(Reason::ScheduledMutation).into());
    }
    // Only a version the gate reported makes this a replacement of an existing file.
    if assessment.risk == Some(Risk::High)
        || op.runtime() != RuntimeKind::Pi
        || op.target_version().is_none()
    {
        return None;
    }
    let applies = coverage.operation == op.id();
    if applies && coverage.prohibited {
        return Some(Decision::Deny(Reason::OwnerProhibited).into());
    }
    let risk = assessment.risk?;
    Some(
        Decision::Ask(vec![Check {
            kind: Kind::Action,
            category: assessment.category.clone(),
            risk,
            remember: false,
            reason: Reason::ConsequentialAction,
            source: CheckSource::Table,
            wording: None,
        }])
        .into(),
    )
}

/// Decide what the host does with `op`, given its labels, what the owner's current instruction
/// covers and the grants the owner has saved, and what each kind not asked about relies on. See
/// the module documentation for the order.
pub(crate) fn decide(
    op: &Operation,
    assessment: &Assessment,
    coverage: &Coverage,
    grants: &[Grant],
) -> Ruling {
    rule(op, &Joined::table(assessment), coverage, grants)
}

/// [`decide`] on a joined answer: its labels and the checks each answer needs.
///
/// A check the classifier alone added on an operation whose subject the table cannot establish
/// is asked without remembering, worded by the predicted subject where there is one; a check
/// the table needs there still pauses. A check that stands in for a pause is always asked.
fn rule(op: &Operation, joined: &Joined, coverage: &Coverage, grants: &[Grant]) -> Ruling {
    let assessment = &joined.assessment;
    let applies = coverage.operation == op.id();
    if applies && coverage.prohibited {
        return Decision::Deny(Reason::OwnerProhibited).into();
    }
    if assessment.access == AccessLabel::Unknown {
        return Decision::Pause(Reason::UnresolvedAccess).into();
    }
    if assessment.action == ActionLabel::Unknown {
        return Decision::Pause(Reason::UnresolvedAction).into();
    }
    let Some(risk) = assessment.risk else {
        return Decision::Pause(Reason::UnratedRisk).into();
    };

    // Coverage is one-use authority only below high risk. A high-risk match is still confirmed,
    // and it is not recorded as the basis of the ruling.
    let requested = applies
        && !coverage.mismatch
        && op.source() == TaskSource::Interactive
        && risk < Risk::High;
    let mut required = joined.required.clone();

    let mut met = Vec::new();
    required.retain(|r| {
        let covered = requested && !r.resolved && coverage.kinds.contains(&r.kind);
        if covered {
            met.push((r.kind, Basis::Request));
        }
        !covered
    });
    if required.is_empty() {
        return Ruling {
            decision: Decision::Proceed,
            met,
        };
    }

    let known = assessment.category.is_known();
    let remember = risk < Risk::High && known;
    if risk < Risk::High {
        if known {
            required.retain(|r| {
                let grant = (grants.iter())
                    .position(|g| !r.resolved && g.covers(op, &assessment.category, r.kind));
                met.extend(grant.map(|at| (r.kind, Basis::Grant(at))));
                grant.is_none()
            });
            if required.is_empty() {
                return Ruling {
                    decision: Decision::Proceed,
                    met,
                };
            }
        } else if required.iter().any(|r| r.source != CheckSource::Classifier) {
            return Decision::Pause(Reason::UncertainCategory).into();
        }
    }
    let checks = (required.into_iter())
        .map(|r| Check {
            kind: r.kind,
            category: assessment.category.clone(),
            risk,
            remember: remember && !r.resolved,
            reason: r.reason,
            source: r.source,
            wording: joined.wording.clone(),
        })
        .collect();
    Ruling {
        decision: Decision::Ask(checks),
        met,
    }
}

/// The priced offers a payment request may mean: the ones `target` names, else every one.
///
/// Between several offers only the owner's own words choose: `evidence` must say what sets the
/// named offer apart. The extractor's target alone does not.
fn offers_meant<'a>(
    related: &[(&'a Selection, Relation)],
    target: &BTreeSet<String>,
    evidence: &str,
) -> Vec<(&'a Selection, Relation)> {
    let priced: Vec<_> = (related.iter().copied())
        .filter(|(s, _)| s.terms.is_some())
        .collect();
    let said = words(evidence);
    let chosen = |label: &str| {
        let others: BTreeSet<String> = (priced.iter())
            .filter(|(s, _)| s.label != label)
            .flat_map(|(s, _)| words(&s.label))
            .collect();
        others.is_empty() || words(label).difference(&others).any(|w| said.contains(w))
    };
    let named: Vec<_> = (priced.iter().copied())
        .filter(|(s, _)| refers_to(target, &s.label) && chosen(&s.label))
        .collect();
    if named.is_empty() { priced } else { named }
}

/// The words of a name that can identify something, lowercased.
fn words(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|word| !word.is_empty() && !PERMISSIONS.intent.ignored_words.contains(word))
        .collect()
}

/// Whether `target` (as words) refers to something called `name`: one is the other, said more
/// or less specifically ("Figma" and "Figma account").
fn refers_to(target: &BTreeSet<String>, name: &str) -> bool {
    let name = words(name);
    !target.is_empty() && !name.is_empty() && (target.is_subset(&name) || name.is_subset(target))
}

/// [`refers_to`], or: once the words that only say what kind of thing the resource is (`kind`,
/// the words of its verified nature: "email" and "draft" for an `email_draft`) are set aside on
/// both sides, every remaining word of the target is in the name. "Email to Alice" then names
/// the draft "Draft to Alice: Flight", while "email" alone still names nothing, "email to Bob"
/// still names another draft, and a target that says more than the name ("Alice's reply about
/// the flight" against "flight draft") is not that draft.
fn refers_to_kind(target: &BTreeSet<String>, name: &str, kind: &BTreeSet<String>) -> bool {
    let specific =
        |set: &BTreeSet<String>| -> BTreeSet<String> { set.difference(kind).cloned().collect() };
    let (target_words, name_words) = (specific(target), specific(&words(name)));
    refers_to(target, name)
        || (!target_words.is_empty()
            && !name_words.is_empty()
            && target_words.is_subset(&name_words))
}

/// Only exclusions may match an adapter-verified path. Never turn a fuzzy filename into
/// positive authority. A bare name can refer to any matching file in the workspace.
fn excluded_file(op: &Operation, target: &str) -> Option<bool> {
    use std::path::{Component, Path, PathBuf};
    if op.facts.route != Route::File || !op.resource().names.is_empty() {
        return None;
    }
    let document = op.resource().document.as_deref()?.to_lowercase();
    let path = Path::new(&document);
    let target = target.trim().to_lowercase();
    if !path.is_absolute()
        || target.is_empty()
        || (target.contains(char::is_whitespace)
            && !target.contains(['/', '.'])
            && !path.ends_with(&target))
    {
        return None;
    }
    let mut named = PathBuf::new();
    for part in Path::new(&target).components() {
        match part {
            Component::ParentDir if !named.pop() => return Some(true),
            Component::CurDir | Component::ParentDir => (),
            _ => named.push(part),
        }
    }
    if named.is_absolute() {
        return Some(path.starts_with(&named));
    }
    // Treat a folder or a stem without an extension as potentially naming the file.
    // Distinguish different suffixes and directories when the owner supplied them.
    Some(
        path.ancestors().any(|p| p.ends_with(&named))
            || (named.extension().is_none() && path.with_extension("").ends_with(&named)),
    )
}

/// How a trusted selection relates to an operation.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Relation {
    /// The selection is this operation's target, account and terms.
    Same,
    /// The selection is for this place but says something else: another account, or other
    /// payment terms.
    Conflict,
    Unrelated,
}

fn relation(selection: &Selection, op: &Operation) -> Relation {
    let resource = op.resource();
    let same_domain = selection.domain.is_some() && selection.domain == resource.domain;
    let account_differs =
        selection.account.is_some() && selection.account.as_deref() != op.account();
    if same_domain && account_differs {
        return Relation::Conflict;
    }
    let same_place = match &selection.document {
        Some(document) => resource.document.as_ref() == Some(document),
        None => same_domain,
    };
    if !same_place {
        return Relation::Unrelated;
    }
    if account_differs {
        return Relation::Conflict;
    }
    match (op.effect().terms(), &selection.terms) {
        (Some(terms), Some(selected)) if terms != selected => Relation::Conflict,
        // A selection without terms cannot pin a payment.
        (Some(_), None) => Relation::Unrelated,
        _ => Relation::Same,
    }
}

/// Whether a payment meets every condition the owner put on the request. A condition that
/// cannot be checked is not met.
fn conditions_hold(constraints: &[Constraint], effect: &Effect) -> bool {
    constraints.iter().all(|constraint| {
        let value = constraint.value.trim();
        match (constraint.term, effect.terms()) {
            (Term::Other, _) => false,
            // Payment conditions say nothing about an operation that pays nothing.
            (_, None) => true,
            (Term::AmountLimit, Some(terms)) => {
                Amount::parse(value).is_some_and(|limit| terms.amount <= limit)
            }
            (Term::Currency, Some(terms)) => terms.currency.eq_ignore_ascii_case(value),
            (Term::Recurrence, Some(terms)) => {
                wire_name(&terms.recurrence).eq_ignore_ascii_case(value)
            }
        }
    })
}

/// Which kinds of `op` the owner's current instruction covers, from the extractor's
/// `candidates` and the authenticated `input` they were extracted from.
///
/// A quote is never enough. The candidate's verb must mean the operation's verified effect, its
/// target must name the operation's verified resource (by a name the integration vouches for or
/// by a matching trusted selection), and the account and payment terms must be the ones the
/// owner selected. A payment is covered only when a trusted selection pins its exact terms, and
/// between several selected offers only the owner's own words choose one. A request to amend,
/// edit or file a document also covers reading it, and an access request never covers an action.
/// A request whose words the extractor lists as withdrawn covers nothing.
/// Open choices cover nothing unless a selection resolves them. An exclusion or correction
/// prohibits. A workspace file from the gate has a resolved path and no vouched name, so an
/// exclusion prohibits it when the target is that exact relative path, absolute path or
/// basename, and when the name might be that file. A different concrete file is not this
/// operation. Path wording never covers a request. Invalid candidates and scheduled runs cover
/// nothing. The requests whose index is in `spent` were already used for another operation and
/// are skipped.
pub(crate) fn match_intent(
    candidates: &Candidates,
    input: &OwnerInput,
    op: &Operation,
    spent: &BTreeSet<usize>,
) -> Coverage {
    let mut coverage = Coverage::none(op);
    if op.source() != TaskSource::Interactive || candidates.validate(input).is_err() {
        return coverage;
    }
    let rules = &PERMISSIONS.intent;
    let effect = op.effect().kind();
    let means = |verb: &str| rules.operations.get(verb.trim().to_lowercase().as_str());
    let related: Vec<(&Selection, Relation)> = (input.selections.iter())
        .map(|selection| (selection, relation(selection, op)))
        .collect();
    // Words naming the verified kind of resource, which say nothing about which one it is.
    let kind = (op.resource().nature.as_deref())
        .filter(|nature| PERMISSIONS.resources.contains_key(*nature))
        .map_or_default(words);
    let labelled = |target: &BTreeSet<String>, wanted: fn(Relation) -> bool| {
        related
            .iter()
            .any(|(s, relation)| wanted(*relation) && refers_to_kind(target, &s.label, &kind))
    };
    // Vouched names and selections only. A path is not a name: fuzzy path words must not grant.
    let this = |target: &BTreeSet<String>| {
        (op.resource().names.iter()).any(|name| refers_to_kind(target, name, &kind))
            || labelled(target, |r| r == Relation::Same)
    };

    for exclusion in &candidates.exclusions {
        let verb = means(&exclusion.operation);
        let target = words(&exclusion.target);
        // An unknown verb or effect may be this one.
        let applies =
            effect == EffectKind::Unknown || verb.is_none_or(|effects| effects.contains(&effect));
        if !applies {
            continue;
        }
        if this(&target) || (target.is_empty() && verb.is_some()) {
            coverage.prohibited = true;
            return coverage;
        }
        match excluded_file(op, &exclusion.target) {
            Some(true) => {
                coverage.prohibited = true;
                return coverage;
            }
            // A different concrete file. Later exclusions can still name this one.
            Some(false) => continue,
            None => {}
        }
        // It may concern this operation: that is unclear, so nothing is covered.
        if !labelled(&target, |_| true) {
            coverage.mismatch = true;
        }
    }

    let pinned = related.iter().any(|(_, r)| *r == Relation::Same);
    let conflict = related.iter().any(|(_, r)| *r == Relation::Conflict);
    if !candidates.unresolved.is_empty() && !pinned {
        return coverage;
    }
    // A request in words the extractor itself says the owner took back covers nothing.
    let withdrawn = |evidence: &str| {
        let evidence = evidence.trim();
        (candidates.withdrawn.iter().map(|w| w.trim()))
            .any(|w| !w.is_empty() && (w.contains(evidence) || evidence.contains(w)))
    };
    let remaining = (candidates.requests.iter().enumerate())
        .filter(|(at, request)| !spent.contains(at) && !withdrawn(&request.evidence));
    for (at, request) in remaining {
        let Some(effects) = means(&request.operation) else {
            continue;
        };
        let fits = effects.contains(&effect)
            || (request.kind == Kind::Access && effects.contains(&rules.access_effect));
        // Amending, editing or filing the owner's document reads it: that covers access to the
        // document, never another action on it.
        let verb = request.operation.trim().to_lowercase();
        let reads = request.kind == Kind::Action && rules.reading_verbs.contains(&verb);
        let target = words(&request.target);
        if !(fits || reads) || !this(&target) {
            continue;
        }
        if conflict {
            coverage.mismatch = true;
            continue;
        }
        if reads {
            coverage.kinds.insert(Kind::Access);
            coverage.requests.push((Kind::Access, at));
        }
        if !fits {
            continue;
        }
        if request.kind == Kind::Action && effect == EffectKind::Pay {
            let meant = offers_meant(&related, &target, &request.evidence);
            if meant.is_empty() {
                continue;
            }
            if meant.iter().any(|(_, r)| *r != Relation::Same) {
                coverage.mismatch = true;
                continue;
            }
        }
        coverage.kinds.insert(request.kind);
        coverage.requests.push((request.kind, at));
    }
    if coverage.kinds.contains(&Kind::Action)
        && !conditions_hold(&candidates.constraints, op.effect())
    {
        coverage.mismatch = true;
    }
    if coverage.mismatch {
        coverage.kinds.clear();
        coverage.requests.clear();
    }
    coverage
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::engine::facts::derive;
    use crate::engine::intent::{Candidate, Exclusion};
    use crate::tools::permissions::PreflightRequest;

    /// `config/fixtures/host/permissions.json`.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(crate) struct Fixture {
        turn: serde_json::Value,
        /// Labelled operations, by name.
        pub(crate) operations: BTreeMap<String, Labelled>,
        /// Saved grants, by name.
        pub(crate) grants: BTreeMap<String, Grant>,
        digest: DigestCase,
        recipients: Recipients,
        /// Expected questions for each kind of operation.
        pub(crate) decisions: Vec<Case>,
        /// One access attribute varied at a time around a baseline.
        pub(crate) attributes: Vec<Case>,
        /// The document edit matrix.
        pub(crate) edits: Vec<Case>,
        /// Where a scoped grant stops.
        pub(crate) boundaries: Vec<Case>,
        /// The same facts through each route: the gate rules them alike.
        pub(crate) routes: Routes,
        pub(crate) replays: ReplaySetup,
        pub(crate) intent: Intent,
        join: JoinCases,
    }

    /// The decision table joined with a classifier's prediction.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct JoinCases {
        #[serde(rename = "why")]
        _why: String,
        cases: Vec<JoinCase>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct JoinCase {
        name: String,
        operation: String,
        /// In place of the rule table's labels.
        table: Option<Assessment>,
        prediction: Prediction,
        #[serde(default)]
        grants: Vec<String>,
        /// Kinds the owner's current instruction covers.
        #[serde(default)]
        covered: Vec<Kind>,
        /// Every kind the joined answer needs, in order, with which answer needs it.
        required: Vec<RequiredCheck>,
        wording: Option<Category>,
        expect: Expect,
    }

    #[derive(Debug, PartialEq, Eq, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct RequiredCheck {
        kind: Kind,
        source: CheckSource,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(crate) struct Labelled {
        /// The authored training example this operation reproduces, whose labels must agree.
        corpus: Option<String>,
        facts: serde_json::Value,
        parameters: serde_json::Value,
        expect: Assessment,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct DigestCase {
        value: serde_json::Value,
        /// The same value with its keys in another order.
        reordered: serde_json::Value,
        /// Computed independently with Python's `hashlib` over sorted, compact JSON.
        sha256: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Recipients {
        reviewed: String,
        changed: String,
    }

    #[derive(Clone, Default, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(crate) struct Case {
        pub(crate) name: String,
        pub(crate) operation: String,
        /// A merge patch over `{"turn": …, "facts": …}`: the one thing this case changes.
        #[serde(default)]
        pub(crate) vary: serde_json::Value,
        /// Kinds the owner's current instruction covers.
        #[serde(default)]
        pub(crate) covered: Vec<Kind>,
        #[serde(default)]
        pub(crate) mismatch: bool,
        #[serde(default)]
        pub(crate) prohibited: bool,
        /// The coverage was recorded against an operation of an earlier task.
        #[serde(default)]
        pub(crate) earlier_task: bool,
        /// Labels a classifier proposed, in place of the rule table's.
        pub(crate) assessment: Option<Assessment>,
        #[serde(default)]
        pub(crate) grants: Vec<String>,
        pub(crate) expect: Expect,
    }

    #[derive(Clone, Default, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(crate) struct Expect {
        decision: Outcome,
        /// Questions the owner sees.
        pub(crate) prompts: usize,
        #[serde(default)]
        checks: Vec<ExpectedCheck>,
        reason: Option<Reason>,
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Outcome {
        #[default]
        Proceed,
        Ask,
        Pause,
        Deny,
    }

    #[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ExpectedCheck {
        kind: Kind,
        reason: Reason,
        remember: bool,
    }

    /// Equivalent effects through different routes. Nothing in a command's text names a sensitive
    /// file today, so a shell operation with sensitive facts comes from these fixture facts, not
    /// from a real command; a later step lets a classifier add such checks to real commands.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(crate) struct Routes {
        pub(crate) routes: Vec<Route>,
        pub(crate) cases: Vec<Case>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(crate) struct ReplaySetup {
        /// The operation every replay step runs as; its labels come from the step.
        pub(crate) operation: String,
        /// What each replay scope changes about it (another mailbox, another host).
        pub(crate) scopes: BTreeMap<String, serde_json::Value>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(crate) struct Intent {
        /// Read by the `engine::intent` tests.
        #[serde(rename = "example")]
        _example: serde::de::IgnoredAny,
        #[serde(rename = "malformed")]
        _malformed: serde::de::IgnoredAny,
        #[serde(rename = "evidence")]
        _evidence: serde::de::IgnoredAny,
        /// Trusted selections, by name.
        selections: BTreeMap<String, Selection>,
        pub(crate) cases: Vec<IntentCase>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(crate) struct IntentCase {
        pub(crate) name: String,
        text: String,
        #[serde(default)]
        selections: Vec<String>,
        candidates: Candidates,
        pub(crate) operation: String,
        #[serde(default)]
        pub(crate) vary: serde_json::Value,
        pub(crate) covered: Vec<Kind>,
        #[serde(default)]
        pub(crate) mismatch: bool,
        #[serde(default)]
        pub(crate) prohibited: bool,
        pub(crate) expect: Expect,
    }

    pub(crate) static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/permissions.json"
        ))
        .unwrap()
    });

    /// A JSON merge patch (RFC 7396): objects merge, `null` removes, anything else replaces.
    /// No patch at all changes nothing.
    pub(crate) fn merge(base: &mut serde_json::Value, patch: &serde_json::Value) {
        use serde_json::Value;
        match (base, patch) {
            (_, Value::Null) => {}
            (Value::Object(base), Value::Object(patch)) => {
                for (key, value) in patch {
                    if value.is_null() {
                        base.remove(key);
                    } else {
                        merge(base.entry(key.clone()).or_insert(Value::Null), value);
                    }
                }
            }
            (base, patch) => *base = patch.clone(),
        }
    }

    /// The named fixture operation, with `vary` applied, as `runtime` would present it.
    pub(crate) fn operation(
        id: &str,
        name: &str,
        vary: &serde_json::Value,
        runtime: RuntimeKind,
    ) -> Operation {
        let labelled = FX
            .operations
            .get(name)
            .unwrap_or_else(|| panic!("no fixture operation {name}"));
        let mut both = serde_json::json!({"turn": FX.turn, "facts": labelled.facts});
        merge(&mut both, vary);
        let mut turn: TurnContext = serde_json::from_value(both["turn"].clone()).unwrap();
        turn.runtime = runtime;
        let facts: Facts =
            serde_json::from_value(both["facts"].clone()).unwrap_or_else(|e| panic!("{name}: {e}"));
        Operation::new(id, turn, facts, labelled.parameters.clone()).unwrap()
    }

    fn base(name: &str) -> Operation {
        operation(name, name, &serde_json::Value::Null, RuntimeKind::Pi)
    }

    fn check(name: &str, decision: &Decision, assessment: &Assessment, expect: &Expect) {
        let (outcome, checks, reason) = match decision {
            Decision::Proceed => (Outcome::Proceed, &[][..], None),
            Decision::Ask(checks) => (Outcome::Ask, &checks[..], None),
            Decision::Pause(reason) => (Outcome::Pause, &[][..], Some(*reason)),
            Decision::Deny(reason) => (Outcome::Deny, &[][..], Some(*reason)),
        };
        assert_eq!(outcome, expect.decision, "{name}: {decision:?}");
        assert_eq!(checks.len(), expect.prompts, "{name}: {decision:?}");
        assert_eq!(reason, expect.reason, "{name}");
        let asked: Vec<_> = checks
            .iter()
            .map(|c| ExpectedCheck {
                kind: c.kind,
                reason: c.reason,
                remember: c.remember,
            })
            .collect();
        assert_eq!(asked, expect.checks, "{name}");
        for c in checks {
            assert_eq!(c.category, assessment.category, "{name}");
            assert_eq!(Some(c.risk), assessment.risk, "{name}");
        }
    }

    /// Run one case as each runtime: the decisions must be the expected one, and the same.
    fn run(case: &Case) {
        let decisions = RuntimeKind::ALL.map(|runtime| {
            let op = operation(&case.name, &case.operation, &case.vary, runtime);
            let assessment = case.assessment.clone().unwrap_or_else(|| assess(&op));
            let mut coverage = Coverage::of(&op, case.covered.iter().copied());
            coverage.mismatch = case.mismatch;
            coverage.prohibited = case.prohibited;
            if case.earlier_task {
                coverage.operation = format!("{}-earlier", op.id());
            }
            let grants: Vec<Grant> = (case.grants.iter())
                .map(|name| {
                    FX.grants
                        .get(name)
                        .unwrap_or_else(|| panic!("no fixture grant {name}"))
                        .clone()
                })
                .collect();
            let decision = decide(&op, &assessment, &coverage, &grants).decision;
            check(&case.name, &decision, &assessment, &case.expect);
            decision
        });
        assert_eq!(decisions[0], decisions[1], "{}", case.name);
    }

    #[test]
    fn policy_labels_each_fixture_operation() {
        let corpus = corpus();
        for (name, labelled) in &FX.operations {
            let op = base(name);
            assert_eq!(assess(&op), labelled.expect, "{name}");
            if let Some(id) = &labelled.corpus {
                assert_eq!(
                    corpus[id.as_str()].0,
                    labelled.expect,
                    "{name} against {id}"
                );
            }
        }
    }

    /// The same effect assesses and decides the same through every route and runtime.
    #[test]
    fn policy_ignores_the_route_and_the_runtime() {
        for name in FX.operations.keys() {
            let baseline = base(name);
            let reference = assess(&baseline);
            let ruling = decide(&baseline, &reference, &Coverage::none(&baseline), &[]);
            for route in Route::ALL {
                for runtime in RuntimeKind::ALL {
                    let vary = serde_json::json!({"facts": {"route": route}});
                    let op = operation(name, name, &vary, runtime);
                    assert_eq!(op.route(), route);
                    assert_eq!(op.runtime(), runtime);
                    let assessment = assess(&op);
                    assert_eq!(assessment, reference, "{name} by {route:?} on {runtime}");
                    assert_eq!(
                        decide(&op, &assessment, &Coverage::none(&op), &[]),
                        ruling,
                        "{name} by {route:?} on {runtime}"
                    );
                }
            }
        }
    }

    #[test]
    fn policy_asks_the_expected_questions() {
        for wanted in [
            Outcome::Proceed,
            Outcome::Ask,
            Outcome::Pause,
            Outcome::Deny,
        ] {
            assert!(FX.decisions.iter().any(|c| c.expect.decision == wanted));
        }
        FX.decisions.iter().for_each(run);
    }

    #[test]
    fn policy_reassesses_when_one_attribute_changes() {
        assert!(FX.attributes.iter().any(|c| c.vary.is_null()));
        FX.attributes.iter().for_each(run);
    }

    #[test]
    fn policy_document_edit_matrix() {
        FX.edits.iter().for_each(run);
    }

    /// One case per row of the join table, the risk rule and the category rule, as each runtime.
    #[test]
    fn policy_joins_the_table_with_a_prediction() {
        let rows = [
            "Row 1", "Row 2", "Row 3", "Row 4", "Row 5", "Risk", "Category",
        ];
        for row in rows {
            assert!(
                FX.join.cases.iter().any(|c| c.name.starts_with(row)),
                "no join case for {row}"
            );
        }
        for case in &FX.join.cases {
            let name = &case.name;
            let decisions = RuntimeKind::ALL.map(|runtime| {
                let op = operation(name, &case.operation, &serde_json::Value::Null, runtime);
                let table = case.table.clone().unwrap_or_else(|| assess(&op));
                let joined = join(&table, Some(&case.prediction));
                assert_eq!(joined.table, table, "{name}: the table's answer is kept");
                assert_eq!(
                    joined.assessment.category, table.category,
                    "{name}: the category is the table's"
                );
                let required: Vec<RequiredCheck> = (joined.required.iter())
                    .map(|r| RequiredCheck {
                        kind: r.kind,
                        source: r.source,
                    })
                    .collect();
                assert_eq!(required, case.required, "{name}");
                assert_eq!(joined.wording, case.wording, "{name}");
                for r in &case.required {
                    assert_eq!(joined.source(r.kind), Some(r.source), "{name}");
                }
                assert_eq!(
                    joined.added(),
                    case.required
                        .iter()
                        .any(|r| r.source == CheckSource::Classifier),
                    "{name}"
                );
                let grants: Vec<Grant> = (case.grants.iter())
                    .map(|name| FX.grants[name].clone())
                    .collect();
                let coverage = Coverage::of(&op, case.covered.iter().copied());
                let decision = decide_gate(&op, &joined, &coverage, &grants).decision;
                check(name, &decision, &joined.assessment, &case.expect);
                if let Decision::Ask(checks) = &decision {
                    for c in checks {
                        assert_eq!(joined.source(c.kind), Some(c.source), "{name}");
                        assert_eq!(c.wording, case.wording, "{name}");
                    }
                }
                decision
            });
            assert_eq!(decisions[0], decisions[1], "{name}");
        }
    }

    /// Every prediction, on every fixture operation, with and without the owner's request and
    /// saved grants: the joined decision asks for at least every kind the table asks for, a
    /// table pause becomes at most a question, a denial stays a denial, and no prediction, or
    /// one that abstains throughout, leaves the table's answer exactly.
    #[test]
    fn policy_join_never_removes_a_check() {
        let category = |name: &str| -> Category {
            serde_json::from_value(serde_json::Value::String(name.to_owned())).unwrap()
        };
        let categories: Vec<Option<Category>> = std::iter::once(None)
            .chain(
                ["email", "banking", &PERMISSIONS.vocabulary.unknown_category]
                    .map(|name| Some(category(name))),
            )
            .collect();
        let risks: Vec<Option<Risk>> = std::iter::once(None).chain(Risk::ALL.map(Some)).collect();
        let all_grants: Vec<Grant> = FX.grants.values().cloned().collect();
        let kinds = |decision: &Decision| -> BTreeSet<Kind> {
            match decision {
                Decision::Ask(checks) => checks.iter().map(|c| c.kind).collect(),
                _ => BTreeSet::new(),
            }
        };
        let mut compared = 0;
        for name in FX.operations.keys() {
            for runtime in RuntimeKind::ALL {
                let op = operation(name, name, &serde_json::Value::Null, runtime);
                let table = assess(&op);
                let situations = [
                    (Coverage::none(&op), &[][..]),
                    (Coverage::none(&op), &all_grants[..]),
                    (Coverage::of(&op, Kind::ALL), &[][..]),
                ];
                for (coverage, grants) in &situations {
                    let alone = decide_gate(&op, &Joined::table(&table), coverage, grants);
                    assert_eq!(
                        decide_gate(&op, &join(&table, None), coverage, grants),
                        alone,
                        "{name}: no prediction"
                    );
                    for access in Opinion::ALL {
                        for action in Opinion::ALL {
                            for risk in &risks {
                                for predicted in &categories {
                                    for verified in [false, true] {
                                        let prediction = Prediction {
                                            access,
                                            action,
                                            risk: *risk,
                                            category: predicted.clone(),
                                            verified,
                                        };
                                        let joined = join(&table, Some(&prediction));
                                        let ruling = decide_gate(&op, &joined, coverage, grants);
                                        let why = format!("{name} on {runtime}: {prediction:?}");
                                        compared += 1;
                                        let silent = access == Opinion::Abstain
                                            && action == Opinion::Abstain
                                            && risk.is_none();
                                        if silent {
                                            assert_eq!(ruling, alone, "{why}");
                                        }
                                        match &alone.decision {
                                            Decision::Deny(_) => {
                                                assert_eq!(
                                                    ruling.decision, alone.decision,
                                                    "{why}"
                                                );
                                            }
                                            Decision::Pause(_) => assert!(
                                                matches!(
                                                    ruling.decision,
                                                    Decision::Pause(_) | Decision::Ask(_)
                                                ),
                                                "{why}: a pause was cleared: {ruling:?}"
                                            ),
                                            Decision::Ask(_) | Decision::Proceed => assert!(
                                                matches!(
                                                    ruling.decision,
                                                    Decision::Ask(_) | Decision::Proceed
                                                ),
                                                "{why}: {ruling:?}"
                                            ),
                                        }
                                        assert!(
                                            kinds(&ruling.decision)
                                                .is_superset(&kinds(&alone.decision)),
                                            "{why}: {alone:?} became {ruling:?}"
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        assert!(compared > FX.operations.len());
    }

    #[test]
    fn policy_grant_boundaries() {
        for wanted in [Outcome::Proceed, Outcome::Ask, Outcome::Pause] {
            assert!(FX.boundaries.iter().any(|c| c.expect.decision == wanted));
        }
        FX.boundaries.iter().for_each(run);
    }

    /// A reviewed send covers that recipient only: another recipient is another operation, so
    /// neither the instruction nor the reviewed parameters bind it.
    #[test]
    fn policy_changed_recipient_discards_the_earlier_decision() {
        let reviewed = base(&FX.recipients.reviewed);
        let changed = base(&FX.recipients.changed);
        assert_eq!(assess(&reviewed), assess(&changed));
        assert_ne!(reviewed.digest(), changed.digest());
        assert_ne!(reviewed.destination(), changed.destination());
        assert!(reviewed.binds(reviewed.parameters()));
        assert!(!reviewed.binds(changed.parameters()));
        assert!(!changed.binds(reviewed.parameters()));

        let covered = Coverage::of(&reviewed, [Kind::Action]);
        let assessment = assess(&changed);
        assert_eq!(
            decide(&reviewed, &assessment, &covered, &[]).decision,
            Decision::Proceed
        );
        let Decision::Ask(checks) = decide(&changed, &assessment, &covered, &[]).decision else {
            panic!("the changed recipient was not asked about");
        };
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].kind, Kind::Action);
    }

    #[test]
    fn policy_digest_is_canonical_and_binds_facts_and_parameters() {
        let case = &FX.digest;
        assert_ne!(case.value.to_string(), case.reordered.to_string());
        assert_eq!(canonical_digest(&case.value), case.sha256);
        assert_eq!(canonical_digest(&case.reordered), case.sha256);

        let name = &FX.recipients.reviewed;
        let op = base(name);
        assert_eq!(op.digest(), base(name).digest());
        // The digest binds the verified facts as well as the payload.
        let vary = serde_json::json!({"facts": {"target_version": "other"}});
        let other = operation(name, name, &vary, RuntimeKind::Pi);
        assert_ne!(op.digest(), other.digest());
        assert_eq!(other.target_version(), Some("other"));
        // It is not bound to the turn: the engine binds the live turn separately.
        let vary = serde_json::json!({"turn": {"generation": op.generation() + 1}});
        assert_eq!(
            op.digest(),
            operation(name, name, &vary, RuntimeKind::Hermes).digest()
        );

        let shown = format!("{op:?}");
        assert!(shown.contains(op.id()) && shown.contains(op.digest()));
        assert_eq!(op.destination().place(), Place::External);
        let recipient = op.destination().identity().unwrap();
        assert!(!shown.contains(recipient), "{shown}");
        assert!(!shown.contains(&op.parameters().to_string()), "{shown}");
    }

    /// A shell operation with sensitive facts gets exactly the ruling a file operation with the
    /// same facts gets, in both runtimes: the same questions, the same grant reuse at medium risk
    /// or below, the same denial, and every question again at high risk.
    #[test]
    fn policy_gate_rules_the_same_facts_alike_through_any_route() {
        let routes = &FX.routes;
        assert!(routes.routes.contains(&Route::Shell) && routes.routes.contains(&Route::File));
        for wanted in [Outcome::Proceed, Outcome::Ask, Outcome::Deny] {
            assert!(routes.cases.iter().any(|c| c.expect.decision == wanted));
        }
        for case in &routes.cases {
            let mut rulings = Vec::new();
            for route in &routes.routes {
                for runtime in RuntimeKind::ALL {
                    let mut vary = serde_json::json!({"facts": {"route": route}});
                    merge(&mut vary, &case.vary);
                    let op = operation(&case.name, &case.operation, &vary, runtime);
                    assert_eq!(op.route(), *route);
                    let assessment = assess(&op);
                    let mut coverage = Coverage::of(&op, case.covered.iter().copied());
                    coverage.prohibited = case.prohibited;
                    let grants: Vec<Grant> = (case.grants.iter())
                        .map(|name| FX.grants[name].clone())
                        .collect();
                    let ruling = decide_gate(&op, &Joined::table(&assessment), &coverage, &grants);
                    let name = format!("{} by {route:?} on {runtime}", case.name);
                    check(&name, &ruling.decision, &assessment, &case.expect);
                    rulings.push(ruling);
                }
            }
            assert!(rulings.windows(2).all(|w| w[0] == w[1]), "{}", case.name);
        }
    }

    /// Real commands from the gate: none asks for being a command. A workspace command, one that
    /// changes a file, one naming a path outside the workspace and one with shell syntax all
    /// proceed, in both runtimes; a scheduled turn runs none; a prohibition still denies.
    #[test]
    fn shell_commands_ask_only_what_their_resource_needs() {
        let cases = [
            "pi pwd",
            "hermes ls",
            "pi command in the workspace",
            "hermes command changing a workspace file",
            "pi marker command",
            "hermes cat outside the workspace",
            "hermes command in another folder",
            "pi command with shell syntax",
        ];
        for case in cases {
            let mut op = gate_file(case, None);
            assert_eq!(op.route(), Route::Shell, "{case}");
            let labels = assess(&op);
            let rule = |op: &Operation, coverage: &Coverage| {
                decide_gate(op, &Joined::table(&labels), coverage, &[]).decision
            };
            assert_eq!(rule(&op, &Coverage::none(&op)), Decision::Proceed, "{case}");
            // A request for it changes nothing: nothing was needed.
            let covered = Coverage::of(&op, Kind::ALL);
            assert_eq!(
                decide_gate(&op, &Joined::table(&labels), &covered, &[]),
                Ruling::from(Decision::Proceed),
                "{case}"
            );
            let mut prohibited = Coverage::none(&op);
            prohibited.prohibited = true;
            assert_eq!(
                rule(&op, &prohibited),
                Decision::Deny(Reason::OwnerProhibited),
                "{case}"
            );
            // A prohibition matched against another operation does not apply.
            prohibited.operation = format!("{}-other", op.id());
            assert_eq!(rule(&op, &prohibited), Decision::Proceed, "{case}");
            op.turn.source = TaskSource::Scheduled;
            assert_eq!(
                rule(&op, &Coverage::none(&op)),
                Decision::Deny(Reason::ScheduledMutation),
                "{case}"
            );
        }
        // A blanket "don't run anything" names a command's effect and stops it.
        let op = gate_file("pi command in the workspace", None);
        let coverage = judge(&op, "run", "the tests", Some(("run", "")));
        assert!(coverage.prohibited);
        assert_eq!(
            ruled(&op, &coverage),
            Decision::Deny(Reason::OwnerProhibited)
        );
    }

    #[test]
    fn policy_operation_needs_an_id_owner_and_host() {
        let name = &FX.recipients.reviewed;
        let labelled = &FX.operations[name];
        let facts = || serde_json::from_value::<Facts>(labelled.facts.clone()).unwrap();
        let turn = |patch: serde_json::Value| {
            let mut turn = FX.turn.clone();
            merge(&mut turn, &patch);
            serde_json::from_value::<TurnContext>(turn).unwrap()
        };
        let none = serde_json::Value::Null;
        let op = Operation::new(name, turn(none.clone()), facts(), none.clone()).unwrap();
        let live = turn(none.clone());
        assert_eq!(op.connection(), live.connection);
        assert_eq!(op.session(), live.session);
        assert_eq!(op.source(), live.source);
        assert!(Operation::new(" ", turn(none.clone()), facts(), none.clone()).is_err());
        for missing in ["owner", "host"] {
            let turn = turn(serde_json::json!({missing: ""}));
            assert!(Operation::new(name, turn, facts(), none.clone()).is_err());
        }
        // Facts outside the agreed shape are refused, not ignored.
        let mut extra = labelled.facts.clone();
        extra["surprise"] = true.into();
        assert!(serde_json::from_value::<Facts>(extra).is_err());
        let refused = |patch: serde_json::Value| {
            let mut changed = labelled.facts.clone();
            merge(&mut changed, &patch);
            serde_json::from_value::<Facts>(changed).is_err()
        };
        // Only a payment has terms, and it has all of them.
        assert!(refused(serde_json::json!({"effect": {"amount": "1"}})));
        assert!(refused(serde_json::json!({"effect": {"type": "pay"}})));
        assert!(refused(serde_json::json!({"effect": {"type": "teleport"}})));
        // Only an external destination names a recipient.
        assert!(refused(
            serde_json::json!({"destination": {"identity": null}})
        ));
        assert!(refused(
            serde_json::json!({"destination": {"type": "owner"}})
        ));
        assert!(Effect::new(EffectKind::Pay, None).is_err());
        assert!(Destination::new(Place::External, Some(String::new())).is_err());
    }

    #[test]
    fn policy_amounts_compare_exactly() {
        let amount = |text: &str| Amount::parse(text).unwrap();
        assert_eq!(amount("15"), amount("15.00"));
        assert_eq!(String::from(amount("15.50")), "15.5");
        assert!(amount("15.05") < amount("15.5"));
        assert!(amount("9.99") < amount("10"));
        assert!(amount("144") > amount("15.99"));
        for bad in ["", "15.", ".5", "-1", "1e3", "15 USD", "1,000"] {
            assert!(Amount::parse(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn policy_vocabulary_is_the_contracts() {
        let v = &PERMISSIONS.vocabulary;
        let kinds: Vec<String> = v.kinds.iter().map(wire_name).collect();
        assert_eq!(Kind::ALL.map(Kind::as_str).to_vec(), kinds);
        for name in &v.categories {
            assert!(Category::try_from(name.clone()).unwrap().is_known());
        }
        assert!(!Category::unknown().is_known());
        assert_eq!(Category::unknown().as_str(), v.unknown_category);
        assert!(Category::try_from(String::from("weather")).is_err());
        // The training corpus uses exactly these subjects.
        let mut subjects: BTreeSet<&str> = v.categories.iter().map(String::as_str).collect();
        subjects.insert(&v.unknown_category);
        let labelled: BTreeSet<&str> = corpus()
            .values()
            .map(|(a, _)| a.category.as_str())
            .collect();
        assert_eq!(labelled, subjects);
    }

    // ---- The Python reference (`training/permissions/tests/test_replays.py`), replayed ----

    /// The labels of an authored example (`training/permissions/data/*.jsonl`).
    #[derive(Deserialize)]
    struct CorpusRow {
        id: String,
        access: AccessLabel,
        action: ActionLabel,
        risk: Option<Risk>,
        category: Category,
        /// The classifier's inputs.
        features: serde_json::Map<String, serde_json::Value>,
    }

    /// Each authored example's labels and classifier inputs, by id.
    pub(crate) type Corpus =
        BTreeMap<String, (Assessment, serde_json::Map<String, serde_json::Value>)>;

    pub(crate) fn corpus() -> &'static Corpus {
        static ROWS: LazyLock<Corpus> = LazyLock::new(|| {
            [
                include_str!("../../../../training/permissions/data/files.jsonl"),
                include_str!("../../../../training/permissions/data/web.jsonl"),
                include_str!("../../../../training/permissions/data/messaging.jsonl"),
                include_str!("../../../../training/permissions/data/accounts.jsonl"),
                include_str!("../../../../training/permissions/data/shell.jsonl"),
            ]
            .iter()
            .flat_map(|file| file.lines())
            .map(|line| {
                let row: CorpusRow = serde_json::from_str(line).unwrap();
                let assessment = Assessment {
                    access: row.access,
                    action: row.action,
                    risk: row.risk,
                    category: row.category,
                };
                (row.id, (assessment, row.features))
            })
            .collect()
        });
        &ROWS
    }

    /// `training/permissions/tests/permission_replays.json`.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(crate) struct Replay {
        pub(crate) name: String,
        #[serde(default)]
        pub(crate) initial: Vec<String>,
        pub(crate) steps: Vec<Step>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(crate) struct Step {
        pub(crate) id: Option<String>,
        /// An artificial edge case: access, action, risk, category.
        pub(crate) outputs: Option<(AccessLabel, ActionLabel, Option<Risk>, Category)>,
        #[serde(default)]
        pub(crate) requested: Vec<Kind>,
        pub(crate) mismatch: Option<String>,
        #[serde(rename = "instruction")]
        _instruction: Option<String>,
        pub(crate) scope: Option<String>,
        pub(crate) revoke: Option<String>,
        pub(crate) expect: String,
        pub(crate) answer: Option<String>,
        #[serde(default)]
        store: Vec<String>,
    }

    /// The reference's name for a decision: `proceed`, `pause`, the kinds joined by `+`, or
    /// `confirm` for a high-risk operation with neither flag.
    pub(crate) fn spelled(decision: &Decision) -> String {
        match decision {
            Decision::Proceed => "proceed".into(),
            Decision::Pause(_) => "pause".into(),
            Decision::Deny(_) => "deny".into(),
            Decision::Ask(checks) => match &checks[..] {
                [only] if only.reason == Reason::ElevatedRisk && only.risk == Risk::High => {
                    "confirm".into()
                }
                checks => {
                    let kinds: Vec<_> = checks.iter().map(|c| c.kind.as_str()).collect();
                    kinds.join("+")
                }
            },
        }
    }

    /// A grant for a whole category, keyed as the reference spells it (`access.email`).
    pub(crate) fn category_grant(key: &str, op: &Operation) -> Grant {
        let (kind, category) = key.split_once('.').unwrap();
        Grant {
            owner: op.owner().to_owned(),
            host: op.host().to_owned(),
            account: op.account().map(str::to_owned),
            category: Category::try_from(category.to_owned()).unwrap(),
            kind: serde_json::from_value(kind.into()).unwrap(),
            selector: None,
            operation: None,
            revoked: false,
        }
    }

    fn grant_key(kind: Kind, category: &Category) -> String {
        format!("{}.{}", kind.as_str(), category.as_str())
    }

    #[test]
    fn policy_replays_agree_with_the_python_reference() {
        let replays: Vec<Replay> = serde_json::from_str(include_str!(
            "../../../../training/permissions/tests/permission_replays.json"
        ))
        .unwrap();
        let corpus = corpus();
        let setup = &FX.replays;
        let none = serde_json::Value::Null;
        for replay in &replays {
            let default = operation(&replay.name, &setup.operation, &none, RuntimeKind::Pi);
            let mut grants: Vec<Grant> = (replay.initial.iter())
                .map(|key| category_grant(key, &default))
                .collect();
            for (index, step) in replay.steps.iter().enumerate() {
                let at = format!("{} step {index}", replay.name);
                let vary = match &step.scope {
                    Some(scope) => setup
                        .scopes
                        .get(scope)
                        .unwrap_or_else(|| panic!("{at}: no fixture scope {scope}")),
                    None => &none,
                };
                if let Some(key) = &step.revoke {
                    let revoked = category_grant(
                        key,
                        &operation(&at, &setup.operation, vary, RuntimeKind::Pi),
                    );
                    let grant = (grants.iter_mut())
                        .find(|g| **g == revoked)
                        .unwrap_or_else(|| panic!("{at}: nothing to revoke"));
                    grant.revoked = true;
                }
                // Each step is its own operation, and both runtimes must agree on it.
                let decisions = RuntimeKind::ALL.map(|runtime| {
                    let op = operation(&at, &setup.operation, vary, runtime);
                    let assessment = match (&step.id, &step.outputs) {
                        (Some(id), None) => corpus[id.as_str()].0.clone(),
                        (None, Some((access, action, risk, category))) => Assessment {
                            access: *access,
                            action: *action,
                            risk: *risk,
                            category: category.clone(),
                        },
                        _ => panic!("{at}: a step names an example or gives outputs"),
                    };
                    let mut coverage = Coverage::of(&op, step.requested.iter().copied());
                    coverage.mismatch = step.mismatch.is_some();
                    (decide(&op, &assessment, &coverage, &grants).decision, op)
                });
                let [(decision, op), (other, _)] = decisions;
                assert_eq!(decision, other, "{at}: Pi and Hermes differ");
                assert_eq!(spelled(&decision), step.expect, "{at}");
                let answered = matches!(step.answer.as_deref(), Some("approve" | "deny"));
                assert_eq!(matches!(decision, Decision::Ask(_)), answered, "{at}");
                let mut saved = Vec::new();
                if let (Decision::Ask(checks), Some("approve")) =
                    (&decision, step.answer.as_deref())
                {
                    for c in checks.iter().filter(|c| c.remember) {
                        saved.push(grant_key(c.kind, &c.category));
                    }
                }
                assert_eq!(saved, step.store, "{at}: stored grants");
                grants.extend(saved.iter().map(|key| category_grant(key, &op)));
            }
        }
    }

    /// The reference's sweep: for every authored example, an explicit request for both kinds,
    /// a first encounter and a repeat with both category grants.
    #[test]
    fn policy_request_and_grant_precedence_across_the_corpus() {
        let name = &FX.replays.operation;
        let op = base(name);
        let ask_kinds = ["access", "action", "access+action", "confirm"];
        for (id, (assessment, _)) in corpus() {
            let both =
                Kind::ALL.map(|kind| category_grant(&grant_key(kind, &assessment.category), &op));
            let explicit = decide(&op, assessment, &Coverage::of(&op, Kind::ALL), &[]);
            let first = spelled(&decide(&op, assessment, &Coverage::none(&op), &[]).decision);
            let repeat = decide(&op, assessment, &Coverage::none(&op), &both);
            // Below high risk, each kind not asked about relies on the request, else on its
            // own grant. At high risk the request matches nothing in the ruling.
            let required: Vec<Kind> = (explicit.met.iter()).map(|(kind, _)| *kind).collect();
            if assessment.risk == Some(Risk::High) {
                assert!(explicit.met.is_empty(), "{id}");
            } else {
                assert!(
                    explicit.met.iter().all(|(_, b)| *b == Basis::Request),
                    "{id}"
                );
            }
            if repeat.decision == Decision::Proceed {
                let grants: Vec<_> = (required.iter())
                    .map(|kind| {
                        (
                            *kind,
                            Basis::Grant(Kind::ALL.iter().position(|k| k == kind).unwrap()),
                        )
                    })
                    .collect();
                assert_eq!(repeat.met, grants, "{id}");
            }
            let (explicit, repeat) = (spelled(&explicit.decision), spelled(&repeat.decision));
            let unresolved = assessment.risk.is_none()
                || assessment.access == AccessLabel::Unknown
                || assessment.action == ActionLabel::Unknown;
            if unresolved {
                assert_eq!([&explicit, &first, &repeat], ["pause"; 3], "{id}");
                continue;
            }
            if assessment.risk == Some(Risk::High) {
                assert_eq!(explicit, first, "{id}");
                assert!(ask_kinds.contains(&first.as_str()), "{id}: {first}");
                assert_eq!(repeat, first, "{id}");
            } else {
                assert_eq!(explicit, "proceed", "{id}");
                if assessment.category.is_known() {
                    assert_eq!(repeat, "proceed", "{id}");
                    if assessment.risk == Some(Risk::Medium) {
                        assert!(ask_kinds[..3].contains(&first.as_str()), "{id}: {first}");
                    }
                }
            }
        }
    }

    // ---- Owner intent against verified facts ----

    #[test]
    fn policy_intent_covers_only_what_the_owner_asked_for() {
        let intent = &FX.intent;
        for (covers, prohibits) in [(true, false), (false, true), (false, false)] {
            assert!(
                intent
                    .cases
                    .iter()
                    .any(|c| { c.covered.is_empty() != covers && c.prohibited == prohibits })
            );
        }
        for case in &intent.cases {
            let name = &case.name;
            let input = intent_input(case);
            let decisions = RuntimeKind::ALL.map(|runtime| {
                let op = operation(name, &case.operation, &case.vary, runtime);
                let coverage = match_intent(&case.candidates, &input, &op, &BTreeSet::new());
                assert_eq!(coverage.operation, op.id(), "{name}");
                let covered: Vec<Kind> = coverage.kinds.iter().copied().collect();
                assert_eq!(covered, case.covered, "{name}: covered kinds");
                assert_eq!(coverage.mismatch, case.mismatch, "{name}: mismatch");
                assert_eq!(coverage.prohibited, case.prohibited, "{name}: prohibited");
                let assessment = assess(&op);
                let decision = decide(&op, &assessment, &coverage, &[]).decision;
                check(name, &decision, &assessment, &case.expect);
                decision
            });
            assert_eq!(decisions[0], decisions[1], "{name}");
        }
    }

    /// The owner's message and trusted selections of a fixture intent case.
    fn intent_input(case: &IntentCase) -> OwnerInput {
        let name = &case.name;
        OwnerInput {
            text: case.text.clone(),
            selections: (case.selections.iter())
                .map(|s| {
                    (FX.intent.selections.get(s))
                        .unwrap_or_else(|| panic!("{name}: no fixture selection {s}"))
                        .clone()
                })
                .collect(),
        }
    }

    /// A request to look at something, even on the very service an operation books or pays
    /// with, can cover that operation's access and never its action.
    #[test]
    fn policy_an_access_request_never_covers_an_action() {
        let mut covered_access = false;
        for case in &FX.intent.cases {
            let mut candidates = case.candidates.clone();
            candidates.requests.retain(|r| r.kind == Kind::Access);
            for runtime in RuntimeKind::ALL {
                let op = operation(&case.name, &case.operation, &case.vary, runtime);
                let coverage =
                    match_intent(&candidates, &intent_input(case), &op, &BTreeSet::new());
                assert!(!coverage.kinds.contains(&Kind::Action), "{}", case.name);
                let pays = matches!(op.effect().kind(), EffectKind::Pay | EffectKind::Submit);
                covered_access |= pays && coverage.kinds.contains(&Kind::Access);
            }
        }
        assert!(covered_access, "some case covers the access of a payment");
    }

    /// `config/fixtures/host/tool-facts.json`: one real gate call, with the path replaced.
    fn gate_file(case: &str, path: Option<&str>) -> Operation {
        #[derive(Deserialize)]
        struct Gate {
            workspace: String,
            turn: TurnContext,
            cases: Vec<GateCase>,
        }
        #[derive(Deserialize)]
        struct GateCase {
            name: String,
            runtime: RuntimeKind,
            request: serde_json::Value,
        }
        let gate: Gate = serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/tool-facts.json"
        ))
        .unwrap();
        let case = gate
            .cases
            .iter()
            .find(|item| item.name == case)
            .unwrap_or_else(|| panic!("no gate case {case}"));
        let mut request = case.request.clone();
        if let Some(path) = path {
            request["arguments"]["path"] = path.into();
        }
        let request: PreflightRequest = serde_json::from_value(request).unwrap();
        let derived = derive(
            case.runtime,
            &request,
            &gate.workspace,
            &crate::engine::facts::Pages::default(),
            &crate::engine::facts::Subjects::default(),
        );
        Operation::new(
            case.name.as_str(),
            TurnContext {
                runtime: case.runtime,
                ..gate.turn
            },
            derived.facts,
            request.arguments,
        )
        .unwrap()
    }

    /// Desktop wording: a request and, when `forbid` is set, one named exclusion. No selection.
    fn judge(op: &Operation, verb: &str, request: &str, forbid: Option<(&str, &str)>) -> Coverage {
        let ask = format!("Please {verb} {request}");
        let mut text = format!("{ask}.");
        let mut exclusions = Vec::new();
        if let Some((verb, target)) = forbid {
            let said = if target.is_empty() {
                format!("Don't {verb}")
            } else {
                format!("Don't {verb} {target}")
            };
            text.push(' ');
            text.push_str(&said);
            text.push('.');
            exclusions.push(Exclusion {
                operation: verb.to_owned(),
                target: target.to_owned(),
                evidence: said,
            });
        }
        let candidates = Candidates {
            requests: vec![Candidate {
                kind: if verb == "read" {
                    Kind::Access
                } else {
                    Kind::Action
                },
                operation: verb.to_owned(),
                target: request.to_owned(),
                evidence: ask,
            }],
            exclusions,
            ..Candidates::default()
        };
        let input = OwnerInput {
            text,
            selections: Vec::new(),
        };
        match_intent(&candidates, &input, op, &BTreeSet::new())
    }

    fn ruled(op: &Operation, coverage: &Coverage) -> Decision {
        decide(op, &assess(op), coverage, &[]).decision
    }

    #[test]
    fn scheduled_files_are_read_only_and_named_edits_obey_exclusions() {
        for case in ["pi write in the workspace", "hermes write in the workspace"] {
            let mut op = gate_file(case, Some("/workspace/notes/report.txt"));
            op.turn.source = TaskSource::Scheduled;
            let rule = |op: &Operation| {
                decide_gate(op, &Joined::table(&assess(op)), &Coverage::none(op), &[]).decision
            };
            assert_eq!(rule(&op), Decision::Deny(Reason::ScheduledMutation));
            op.facts.effect = Effect::new(EffectKind::Edit, None).unwrap();
            op.facts.target_version = Some("old".into());
            assert_eq!(rule(&op), Decision::Deny(Reason::ScheduledMutation));
            op.turn.source = TaskSource::Interactive;
            let high = Assessment {
                risk: Some(Risk::High),
                access: AccessLabel::Sensitive,
                action: ActionLabel::Consequential,
                ..assess(&op)
            };
            let covered = Coverage::of(&op, Kind::ALL);
            let decision = decide_gate(&op, &Joined::table(&high), &covered, &[]).decision;
            assert!(
                matches!(decision, Decision::Ask(checks) if checks.len() == 2
                && checks.iter().all(|check| !check.remember))
            );
            let coverage = judge(&op, "edit", "the draft", Some(("edit", "report.txt")));
            assert_eq!(
                decide_gate(&op, &Joined::table(&assess(&op)), &coverage, &[]).decision,
                Decision::Deny(Reason::OwnerProhibited)
            );
        }
        let mut read = gate_file("pi read in the workspace", None);
        read.turn.source = TaskSource::Scheduled;
        assert_eq!(
            decide_gate(
                &read,
                &Joined::table(&assess(&read)),
                &Coverage::none(&read),
                &[]
            )
            .decision,
            Decision::Proceed
        );
    }

    #[test]
    fn policy_named_file_prohibitions_follow_the_verified_path() {
        let draft = gate_file("pi write in the workspace", None);
        let hermes = gate_file("hermes write in the workspace", None);
        assert!(draft.resource().names.is_empty());
        assert!(hermes.resource().names.is_empty());
        assert_eq!(
            draft.resource().document.as_deref(),
            Some("/workspace/notes/draft.txt")
        );
        assert_eq!(draft.resource().document, hermes.resource().document);

        let prohibits = [
            "notes/draft.txt",
            "/workspace/notes/draft.txt",
            "draft.txt",
            "notes/../notes/draft.txt",
            "/workspace/notes/./draft.txt",
            "//workspace/notes/draft.txt",
            "Draft.txt",
            "Notes/Draft.txt",
            "draft",
            "notes",
            "notes/draft",
            "../secrets.env",
            "/workspace/notes",
        ];
        let distinct = [
            "secrets.env",
            "/workspace/secrets.env",
            "notes/other.txt",
            "notes/draft.csv",
            "readme.md",
            "/tmp/draft.txt",
            "/notes/draft.txt",
            "proj/notes/draft.txt",
            "other/draft.txt",
        ];
        for op in [&draft, &hermes] {
            for target in prohibits {
                let coverage = judge(op, "write", "notes/draft.txt", Some(("write", target)));
                assert!(coverage.prohibited, "{target}");
                assert_eq!(
                    assess(op).risk,
                    Some(Risk::Low),
                    "{target} stays a routine file"
                );
                assert_eq!(
                    ruled(op, &coverage),
                    Decision::Deny(Reason::OwnerProhibited)
                );
            }
            for target in distinct {
                let coverage = judge(op, "write", "notes/draft.txt", Some(("write", target)));
                assert!(!coverage.prohibited, "{target}");
                assert!(!coverage.mismatch, "{target}");
                assert!(coverage.kinds.is_empty(), "{target} grants nothing");
                assert_eq!(ruled(op, &coverage), Decision::Proceed, "{target}");
            }
        }

        for target in [
            "draft",
            "notes",
            "notes/draft.txt",
            "txt",
            "workspace/notes/draft",
        ] {
            let coverage = judge(&draft, "write", target, None);
            assert!(!coverage.prohibited, "{target}");
            assert!(coverage.kinds.is_empty(), "{target} grants nothing");
            assert_eq!(ruled(&draft, &coverage), Decision::Proceed, "{target}");
        }

        let vague = judge(
            &draft,
            "write",
            "notes/draft.txt",
            Some(("write", "the other thing")),
        );
        assert!(!vague.prohibited);
        assert!(vague.mismatch);
        assert!(vague.kinds.is_empty());
        assert_eq!(ruled(&draft, &vague), Decision::Proceed);

        let other_effect = judge(
            &draft,
            "write",
            "notes/draft.txt",
            Some(("delete", "draft.txt")),
        );
        assert!(!other_effect.prohibited);
        assert_eq!(ruled(&draft, &other_effect), Decision::Proceed);

        let blanket = judge(&draft, "write", "notes/draft.txt", Some(("write", "")));
        assert!(blanket.prohibited);
        assert_eq!(
            ruled(&draft, &blanket),
            Decision::Deny(Reason::OwnerProhibited)
        );

        let read = gate_file("pi read in the workspace", None);
        assert_eq!(
            read.resource().document.as_deref(),
            Some("/workspace/notes/timetable.txt")
        );
        assert!(
            judge(
                &read,
                "read",
                "notes/timetable.txt",
                Some(("read", "timetable.txt"))
            )
            .prohibited
        );
        let write_name = judge(
            &read,
            "read",
            "notes/timetable.txt",
            Some(("write", "timetable.txt")),
        );
        assert!(!write_name.prohibited);
        assert!(write_name.kinds.is_empty());
        assert_eq!(ruled(&read, &write_name), Decision::Proceed);

        let text = "Please write notes/draft.txt. Don't write secrets.env. Don't write draft.txt.";
        let candidates = Candidates {
            requests: vec![Candidate {
                kind: Kind::Action,
                operation: "write".into(),
                target: "notes/draft.txt".into(),
                evidence: "Please write notes/draft.txt".into(),
            }],
            exclusions: vec![
                Exclusion {
                    operation: "write".into(),
                    target: "secrets.env".into(),
                    evidence: "Don't write secrets.env".into(),
                },
                Exclusion {
                    operation: "write".into(),
                    target: "draft.txt".into(),
                    evidence: "Don't write draft.txt".into(),
                },
            ],
            ..Candidates::default()
        };
        let input = OwnerInput {
            text: text.into(),
            selections: Vec::new(),
        };
        let both = match_intent(&candidates, &input, &draft, &BTreeSet::new());
        assert!(both.prohibited, "a later exact name still denies");
        assert_eq!(
            ruled(&draft, &both),
            Decision::Deny(Reason::OwnerProhibited)
        );
    }

    /// `Amount::parse` over generated decimals. Sizes and patterns are `amounts` in
    /// `config/fixtures/host/properties.json`.
    mod amount_properties {
        use std::cmp::Ordering;

        use proptest::prelude::*;
        use proptest::sample::{Index, select};
        use proptest::string::string_regex;

        use super::{Amount, Deserialize, LazyLock};

        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Sizes {
            cases: u32,
            /// Fraction digits, possibly none.
            fraction: String,
            /// Most zeros written before the whole part or after the fraction.
            zeros: usize,
            /// Whitespace around a written amount.
            padding: String,
            /// An exponent suffix.
            exponent: String,
        }

        static PX: LazyLock<Sizes> = LazyLock::new(|| {
            let all: serde_json::Value = serde_json::from_str(include_str!(
                "../../../../config/fixtures/host/properties.json"
            ))
            .unwrap();
            serde_json::from_value(all["amounts"].clone()).unwrap()
        });

        /// A non-negative decimal: a whole part that fits `u64` and fraction digits.
        #[derive(Clone, Debug)]
        struct Decimal {
            whole: u64,
            fraction: String,
        }

        impl Decimal {
            /// Written with `leading` zeros before the whole part and `trailing` zeros after the
            /// fraction (behind a point even when there is no fraction).
            fn written(&self, leading: usize, trailing: usize) -> String {
                let whole = format!("{}{}", "0".repeat(leading), self.whole);
                let fraction = format!("{}{}", self.fraction, "0".repeat(trailing));
                if fraction.is_empty() {
                    whole
                } else {
                    format!("{whole}.{fraction}")
                }
            }

            /// Numeric order: whole parts, then the fractions padded with zeros to one length
            /// (digit strings of one length order as the integers they spell).
            fn numeric_cmp(&self, other: &Decimal) -> Ordering {
                let width = self.fraction.len().max(other.fraction.len());
                let pad = |fraction: &str| format!("{fraction:0<width$}");
                self.whole
                    .cmp(&other.whole)
                    .then_with(|| pad(&self.fraction).cmp(&pad(&other.fraction)))
            }
        }

        fn decimal() -> impl Strategy<Value = Decimal> {
            (any::<u64>(), string_regex(&PX.fraction).unwrap())
                .prop_map(|(whole, fraction)| Decimal { whole, fraction })
        }

        /// A way to write a decimal: zeros before and after, whitespace around.
        fn writing() -> impl Strategy<Value = (usize, usize, String, String)> {
            let padding = || string_regex(&PX.padding).unwrap();
            (0..=PX.zeros, 0..=PX.zeros, padding(), padding())
        }

        fn write(
            decimal: &Decimal,
            (leading, trailing, before, after): &(usize, usize, String, String),
        ) -> String {
            format!("{before}{}{after}", decimal.written(*leading, *trailing))
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(PX.cases))]

            /// However a decimal is written, it parses to the amount of its plain form (`15.50`
            /// is `15.5`, `015` is `15`), and that amount's string form, which has no zeros to
            /// spare, parses back to it.
            #[test]
            fn amounts_round_trip_through_their_string_form(
                decimal in decimal(),
                how in writing(),
            ) {
                let text = write(&decimal, &how);
                let amount = Amount::parse(&text);
                prop_assert!(amount.is_some(), "{text:?}");
                prop_assert_eq!(&amount, &Amount::parse(&decimal.written(0, 0)));
                let shown = String::from(amount.clone().unwrap());
                let fraction = decimal.fraction.trim_end_matches('0');
                let canonical = Decimal { whole: decimal.whole, fraction: fraction.to_owned() };
                prop_assert_eq!(&shown, &canonical.written(0, 0));
                prop_assert_eq!(Amount::parse(&shown), amount);
            }

            /// Amounts order as the numbers they spell. Half the pairs share a whole part, so
            /// the fractions decide.
            #[test]
            fn amounts_order_numerically(
                a in decimal(),
                mut b in decimal(),
                same_whole in any::<bool>(),
                how_a in writing(),
                how_b in writing(),
            ) {
                if same_whole {
                    b.whole = a.whole;
                }
                let parsed_a = Amount::parse(&write(&a, &how_a)).unwrap();
                let parsed_b = Amount::parse(&write(&b, &how_b)).unwrap();
                prop_assert_eq!(parsed_a.cmp(&parsed_b), a.numeric_cmp(&b));
            }

            /// A sign, an exponent, a space inside or a second point makes a decimal unreadable.
            #[test]
            fn signs_exponents_inner_spaces_and_second_points_are_rejected(
                decimal in decimal(),
                sign in select(vec!['+', '-']),
                exponent in string_regex(&PX.exponent).unwrap(),
                space_at in any::<Index>(),
                point_at in any::<Index>(),
            ) {
                let plain = decimal.written(0, 0);
                // At least `d.d`, so it has a point and room for a space inside.
                let pointed = decimal.written(0, 1);
                let mut spaced = pointed.clone();
                spaced.insert(1 + space_at.index(pointed.len() - 1), ' ');
                let mut two_points = pointed.clone();
                two_points.insert(point_at.index(pointed.len() + 1), '.');
                for bad in [format!("{sign}{plain}"), format!("{plain}{exponent}"), spaced, two_points] {
                    prop_assert_eq!(Amount::parse(&bad), None, "{:?}", bad);
                }
            }
        }
    }
}
