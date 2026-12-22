//! Fixed protocol and storage contracts: values that must be identical on every machine and
//! across versions (wire identifiers, error codes, frame bounds, record and session formats, SQL
//! schema). None is an environment setting.
//!
//! A contract only Rust reads is a typed static here (`RPC`, `ACP`, `SYNC`, `RECORDS`,
//! `SESSIONS`, `OLLAMA`, `FILES`), and an enum's wire names are written once in `wire_enum!`.
//! A contract something else reads too (the hooks, the training scripts, SQL, owner-facing
//! text) stays a file under `config/contracts/`, embedded at compile time, parsed strictly and
//! validated once. `force_all` loads every one, so a malformed resource fails `cargo test`
//! before it can ship.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use anyhow::{Result, bail, ensure};
use data_encoding::HEXLOWER;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::api::AuditOutcome;
use crate::engine::intent::Term;
use crate::engine::operations::Source;
use crate::engine::policy::{
    AccessLabel, ActionLabel, Audience, CheckSource, EffectKind, Kind, Reason, Risk, Sensitivity,
};
use crate::runtime::RuntimeKind;
use crate::schedule::{Frequency, ScheduleStatus};

macro_rules! resource {
    ($file:literal) => {
        (
            concat!("config/contracts/", $file),
            include_str!(concat!("../../../config/contracts/", $file)),
        )
    };
}

/// Parse and validate one embedded contract. Panics with its name: only a broken build can fail.
fn load<T: DeserializeOwned>((name, text): (&str, &str), validate: fn(&T) -> Result<()>) -> T {
    let value: T = crate::config::defaults::embedded(name, text);
    validate(&value).unwrap_or_else(|e| panic!("packaged {name} is invalid: {e:#}"));
    value
}

pub static MCP: LazyLock<McpContract> =
    LazyLock::new(|| load(resource!("mcp.json"), McpContract::validate));
pub static PREFLIGHT: LazyLock<PreflightContract> =
    LazyLock::new(|| load(resource!("preflight.json"), PreflightContract::validate));
pub static STORAGE: LazyLock<StorageContract> =
    LazyLock::new(|| load(resource!("storage.json"), |_| Ok(())));
pub static SCHEDULES: LazyLock<SchedulesContract> =
    LazyLock::new(|| load(resource!("schedules.json"), SchedulesContract::validate));
pub static RUNTIMES: LazyLock<RuntimesContract> =
    LazyLock::new(|| load(resource!("runtimes.json"), RuntimesContract::validate));
pub static PI_SESSION: LazyLock<PiSessionContract> =
    LazyLock::new(|| load(resource!("pi-session.json"), PiSessionContract::validate));
pub static HERMES_SESSION: LazyLock<HermesSessionContract> = LazyLock::new(|| {
    load(
        resource!("hermes-session.json"),
        HermesSessionContract::validate,
    )
});

pub(crate) static PERMISSIONS: LazyLock<PermissionsContract> =
    LazyLock::new(|| load(resource!("permissions.json"), PermissionsContract::validate));
pub(crate) static PERMISSION_STORE: LazyLock<PermissionStoreContract> = LazyLock::new(|| {
    load(
        resource!("permission-store.json"),
        PermissionStoreContract::validate,
    )
});
pub(crate) const PERMISSIONS_SQL: &str = resource!("permissions.sql").1;

pub(crate) static PERMISSION_FEATURES: LazyLock<PermissionFeaturesContract> = LazyLock::new(|| {
    load(
        resource!("permission-features.json"),
        PermissionFeaturesContract::validate,
    )
});
pub(crate) static INTENT: LazyLock<IntentContract> =
    LazyLock::new(|| load(resource!("intent.json"), IntentContract::validate));
pub(crate) static PAGE_SUBJECT: LazyLock<PageSubjectContract> = LazyLock::new(|| {
    load(
        resource!("page-subject.json"),
        PageSubjectContract::validate,
    )
});

/// `config/contracts/store.sql`: the local store schema, applied on every open.
pub const STORE_SQL: &str = resource!("store.sql").1;
pub const SCHEDULES_SQL: &str = resource!("schedules.sql").1;
pub static SCHEDULE_QUERIES: LazyLock<ScheduleQueries> = LazyLock::new(|| {
    let (name, text) = resource!("schedule-queries.sql");
    let queries = ScheduleQueries::parse(text)
        .unwrap_or_else(|e| panic!("packaged {name} is invalid: {e:#}"));
    queries
        .validate()
        .unwrap_or_else(|e| panic!("packaged {name} is invalid: {e:#}"));
    queries
});

/// Loads and validates every embedded resource, so a broken one fails a test by name and not
/// the first start that happens to read it.
#[cfg(test)]
pub(crate) fn force_all() {
    use crate::config::{defaults, limits, operational, timing};
    LazyLock::force(&MCP);
    LazyLock::force(&PREFLIGHT);
    LazyLock::force(&STORAGE);
    LazyLock::force(&SCHEDULES);
    LazyLock::force(&RUNTIMES);
    LazyLock::force(&PI_SESSION);
    LazyLock::force(&HERMES_SESSION);
    LazyLock::force(&SCHEDULE_QUERIES);
    LazyLock::force(&PERMISSIONS);
    LazyLock::force(&PERMISSION_FEATURES);
    LazyLock::force(&INTENT);
    LazyLock::force(&PAGE_SUBJECT);
    LazyLock::force(&PERMISSION_STORE);
    LazyLock::force(&crate::engine::facts::TOOL_FACTS);
    crate::engine::force_contracts();
    LazyLock::force(&defaults::HOST);
    LazyLock::force(&defaults::MODEL);
    LazyLock::force(&defaults::ENV);
    LazyLock::force(&defaults::DEV);
    LazyLock::force(&operational::PACKAGED);
    LazyLock::force(&timing::PACKAGED);
    LazyLock::force(&limits::PACKAGED);
}

/// The wire name serde gives a unit variant (`rename_all` on the enum decides it).
pub(crate) fn wire_name<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(name)) => name,
        other => panic!("not a unit variant: {other:?}"),
    }
}

/// An enum whose every variant has one wire name, written once beside it. Generates the enum,
/// `ALL` (in the order written), `as_str` and serde impls that read and write that name.
macro_rules! wire_enum {
    (
        $(#[$meta:meta])*
        $vis:vis enum $name:ident {
            $($(#[$variant_meta:meta])* $variant:ident => $wire:literal),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        $vis enum $name {
            $($(#[$variant_meta])* $variant),+
        }

        impl $name {
            $vis const ALL: [$name; [$($wire),+].len()] = [$($name::$variant),+];

            /// The stable wire name.
            $vis fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $wire),+
                }
            }
        }

        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(self.as_str())
            }
        }

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let name = <std::borrow::Cow<'de, str> as serde::Deserialize>::deserialize(d)?;
                $name::ALL
                    .into_iter()
                    .find(|variant| variant.as_str() == name)
                    .ok_or_else(|| serde::de::Error::unknown_variant(&name, &[$($wire),+]))
            }
        }
    };
}
pub(crate) use wire_enum;

pub fn fill(template: &str, values: &[(&str, &str)]) -> String {
    values
        .iter()
        .fold(template.to_owned(), |text, (name, value)| {
            text.replace(&format!("{{{name}}}"), value)
        })
}

fn placeholders(template: &str, names: &[&str]) -> Result<()> {
    for name in names {
        ensure!(
            template.contains(&format!("{{{name}}}")),
            "{template:?} must mention {{{name}}}"
        );
    }
    Ok(())
}

/// Unix permission bits.
#[derive(Debug)]
pub struct FilesContract {
    /// Mode of files holding a secret (the host key, runtime credentials).
    pub private_mode: u32,
    /// Mode of a directory only the owner may enter (the permission store).
    pub private_dir_mode: u32,
    pub executable_bits: u32,
}

pub static FILES: FilesContract = FilesContract {
    private_mode: 0o600,
    private_dir_mode: 0o700,
    executable_bits: 0o111,
};

/// `config/contracts/permissions.json`: the permission vocabulary and the versioned decision
/// table [`crate::engine::policy`] assesses operations with. Shared with the training corpus
/// (`training/permissions/corpus.py`), whose labels use the same words.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PermissionsContract {
    /// Recorded with every decision. Bump it with any change to the tables below.
    pub policy_version: u32,
    pub vocabulary: PermissionVocabulary,
    /// What a verified kind of document or location is about and how protected it is.
    pub resources: BTreeMap<String, ResourceRule>,
    pub effects: BTreeMap<EffectKind, EffectRule>,
    /// What reaching each audience adds to an operation. An unknown audience has no entry.
    pub audiences: BTreeMap<Audience, Outcome>,
    /// The least risk of an operation over many sensitive items at once.
    pub bulk_sensitive_risk: Risk,
    pub intent: IntentRules,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PermissionVocabulary {
    pub kinds: Vec<Kind>,
    pub access: Vec<AccessLabel>,
    pub action: Vec<ActionLabel>,
    pub risks: Vec<Risk>,
    pub categories: Vec<String>,
    pub unknown_category: String,
    pub reasons: Vec<Reason>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourceRule {
    pub category: String,
    pub sensitivity: Sensitivity,
}

/// What an effect amounts to, by the sensitivity of what it touches.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EffectRule {
    /// Whether the effect shows the resource's content to the runtime or sends it on.
    pub exposes: bool,
    pub none: Outcome,
    pub low: Outcome,
    pub medium: Outcome,
    pub high: Outcome,
}

impl EffectRule {
    pub(crate) fn outcome(&self, sensitivity: Sensitivity) -> Outcome {
        match sensitivity {
            Sensitivity::None => self.none,
            Sensitivity::Low => self.low,
            Sensitivity::Medium => self.medium,
            Sensitivity::High => self.high,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Outcome {
    pub action: ActionLabel,
    pub risk: Risk,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct IntentRules {
    /// The effects each verb of an owner request can mean. A verb not listed matches nothing.
    pub operations: BTreeMap<String, Vec<EffectKind>>,
    /// The effect a request for access asks for, whatever the operation then does.
    pub access_effect: EffectKind,
    /// Verbs whose request also covers reading the resource they change: amending, editing
    /// or filing the owner's own document reads it.
    pub reading_verbs: BTreeSet<String>,
    /// Words that name nothing ("my", "the", "it").
    pub ignored_words: BTreeSet<String>,
    /// Opening and closing quotation marks: text between them is quoted, not said.
    pub quotes: Vec<(char, char)>,
}

impl PermissionsContract {
    fn validate(&self) -> Result<()> {
        let v = &self.vocabulary;
        ensure!(self.policy_version > 0, "policy_version must be positive");
        ensure!(v.kinds == Kind::ALL, "kinds must list every kind in order");
        ensure!(
            v.access == AccessLabel::ALL && v.action == ActionLabel::ALL,
            "access and action must list every label in order"
        );
        ensure!(v.risks == Risk::ALL, "risks must rise from low to high");
        ensure!(
            v.reasons == Reason::ALL,
            "reasons must list every reason code in order"
        );
        let token =
            |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_lowercase() || c == '_');
        let categories: BTreeSet<_> = v.categories.iter().collect();
        ensure!(
            categories.len() == v.categories.len() && v.categories.iter().all(|c| token(c)),
            "categories must be distinct lowercase words"
        );
        ensure!(
            token(&v.unknown_category) && !categories.contains(&v.unknown_category),
            "the unknown category must not be one of the subjects"
        );
        for (name, rule) in &self.resources {
            ensure!(token(name), "resource {name:?} is not a lowercase word");
            ensure!(
                categories.contains(&rule.category),
                "resource {name} has the unknown category {}",
                rule.category
            );
        }
        for kind in EffectKind::ALL {
            let Some(rule) = self.effects.get(&kind) else {
                ensure!(
                    kind == EffectKind::Unknown,
                    "no rule for the {} effect",
                    wire_name(&kind)
                );
                continue;
            };
            ensure!(kind != EffectKind::Unknown, "an unknown effect has no rule");
            let outcomes = Sensitivity::ALL.map(|s| rule.outcome(s));
            ensure!(
                outcomes.iter().all(|o| o.action != ActionLabel::Unknown),
                "the {} effect has an unknown action",
                wire_name(&kind)
            );
            ensure!(
                outcomes.windows(2).all(|w| w[0].risk <= w[1].risk),
                "the {} effect's risk must not fall as sensitivity rises",
                wire_name(&kind)
            );
        }
        for audience in Audience::ALL {
            let known = audience != Audience::Unknown;
            ensure!(
                self.audiences.contains_key(&audience) == known,
                "audiences must rate every audience except the unknown one"
            );
        }
        ensure!(
            self.audiences
                .values()
                .all(|o| o.action != ActionLabel::Unknown),
            "an audience has an unknown action"
        );
        for (verb, effects) in &self.intent.operations {
            ensure!(
                token(verb) && !effects.is_empty() && !effects.contains(&EffectKind::Unknown),
                "intent operation {verb:?} must be a lowercase word with known effects"
            );
        }
        ensure!(
            (self.intent.reading_verbs.iter())
                .all(|verb| self.intent.operations.contains_key(verb)),
            "every reading verb must be an intent operation"
        );
        ensure!(
            self.intent.access_effect != EffectKind::Unknown,
            "the access effect must be a known effect"
        );
        ensure!(
            !self.intent.quotes.is_empty(),
            "no quotation marks are defined"
        );
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PermissionStoreContract {
    pub pragmas: Vec<(String, String)>,
    /// What `PRAGMA quick_check` answers for an intact database.
    pub healthy: String,
    /// Starts the line that opens each migration in `permissions.sql`, followed by its version.
    pub migration_marker: String,
    /// Suffixes of the files SQLite keeps beside the database. Each is owner-only.
    pub side_files: Vec<String>,
    pub history: HistoryText,
    pub grants: GrantText,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HistoryText {
    /// Each category, and the unknown one, as the owner would name it.
    pub subjects: BTreeMap<String, String>,
    /// The first sentence whose outcome matches, and whose source and kind match or are `null`,
    /// describes an event.
    pub sentences: Vec<HistorySentence>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HistorySentence {
    pub outcome: AuditOutcome,
    pub source: Option<Source>,
    pub kind: Option<Kind>,
    /// Which answer required the check; absent matches any.
    #[serde(default)]
    pub check: Option<CheckSource>,
    /// Mentions `{subject}`.
    pub text: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GrantText {
    pub unnamed_account: String,
    pub scopes: ScopeText,
    /// Each effect a grant can be limited to, as a gerund.
    pub effects: BTreeMap<EffectKind, String>,
    /// Mentions `{effect}`.
    pub effect_only: String,
    /// Mentions `{scope}` and `{effect}`.
    pub scope_and_effect: String,
}

/// Each mentions `{target}`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScopeText {
    pub document: String,
    pub folder: String,
    pub domain: String,
}

impl PermissionStoreContract {
    fn validate(&self) -> Result<()> {
        ensure!(
            !self.pragmas.is_empty()
                && !self.healthy.is_empty()
                && !self.migration_marker.is_empty()
                && !self.side_files.is_empty(),
            "pragmas, the health answer, the migration marker and side files are required"
        );
        let vocabulary = &PERMISSIONS.vocabulary;
        let mut wanted: BTreeSet<&String> = vocabulary.categories.iter().collect();
        wanted.insert(&vocabulary.unknown_category);
        ensure!(
            self.history.subjects.keys().collect::<BTreeSet<_>>() == wanted,
            "history must name every category and the unknown one"
        );
        for sentence in &self.history.sentences {
            placeholders(&sentence.text, &["subject"])?;
        }
        for outcome in AUDIT_OUTCOMES {
            ensure!(
                self.history.sentences.iter().any(|s| s.outcome == outcome
                    && s.source.is_none()
                    && s.kind.is_none()
                    && s.check.is_none()),
                "the {} outcome needs a sentence for any source and kind",
                wire_name(&outcome)
            );
        }
        let text = &self.grants;
        for scope in [
            &text.scopes.document,
            &text.scopes.folder,
            &text.scopes.domain,
        ] {
            placeholders(scope, &["target"])?;
        }
        placeholders(&text.effect_only, &["effect"])?;
        placeholders(&text.scope_and_effect, &["scope", "effect"])?;
        for effect in EffectKind::ALL {
            ensure!(
                text.effects.contains_key(&effect) == (effect != EffectKind::Unknown),
                "grant text must name every known effect"
            );
        }
        Ok(())
    }
}

pub(crate) const AUDIT_OUTCOMES: [AuditOutcome; 10] = [
    AuditOutcome::Requested,
    AuditOutcome::Allowed,
    AuditOutcome::Denied,
    AuditOutcome::Expired,
    AuditOutcome::Cancelled,
    AuditOutcome::Revoked,
    AuditOutcome::Dispatched,
    AuditOutcome::Completed,
    AuditOutcome::Failed,
    AuditOutcome::Unknown,
];

/// JSON-RPC 2.0: the version tag and the error codes EVY sends and reads.
#[derive(Debug)]
pub struct RpcContract {
    pub jsonrpc: &'static str,
    pub codes: RpcCodes,
}

#[derive(Debug)]
pub struct RpcCodes {
    pub parse_error: i64,
    pub invalid_request: i64,
    pub method_not_found: i64,
    pub invalid_params: i64,
    pub internal_error: i64,
    pub resource_not_found: i64,
}

pub static RPC: RpcContract = RpcContract {
    jsonrpc: "2.0",
    codes: RpcCodes {
        parse_error: -32700,
        invalid_request: -32600,
        method_not_found: -32601,
        invalid_params: -32602,
        internal_error: -32603,
        resource_not_found: -32002,
    },
};

/// The Agent Client Protocol as EVY speaks it.
#[derive(Debug)]
pub struct AcpContract {
    pub client_name: &'static str,
    pub protocol_version: u16,
    pub methods: AcpMethods,
    pub first_connection_id: u64,
}

#[derive(Debug)]
pub struct AcpMethods {
    pub initialize: &'static str,
    pub session_new: &'static str,
    pub session_load: &'static str,
    pub session_list: &'static str,
    pub session_close: &'static str,
    pub session_prompt: &'static str,
    pub session_cancel: &'static str,
    pub request_permission: &'static str,
    pub session_update: &'static str,
}

pub static ACP: AcpContract = AcpContract {
    client_name: "evy-host",
    protocol_version: 1,
    methods: AcpMethods {
        initialize: "initialize",
        session_new: "session/new",
        session_load: "session/load",
        session_list: "session/list",
        session_close: "session/close",
        session_prompt: "session/prompt",
        session_cancel: "session/cancel",
        request_permission: "session/request_permission",
        session_update: "session/update",
    },
    first_connection_id: 1,
};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpContract {
    /// The server name in both runtime profiles.
    pub server_name: String,
    pub scheme: String,
    pub route: String,
    pub authorization_scheme: String,
    /// Supported protocol versions, preferred first (the fallback for an unknown request).
    pub protocols: Vec<String>,
    pub methods: McpMethods,
    /// Content block type of every tool result.
    pub content_type: String,
    pub tools: Vec<McpTool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpMethods {
    pub initialize: String,
    pub ping: String,
    pub tools_list: String,
    pub tools_call: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpTool {
    pub name: String,
    pub description: String,
    pub action: ToolAction,
    pub input_schema: serde_json::Value,
}

/// Every tool handler the host implements. Each is declared exactly once in `mcp.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolAction {
    Time,
    List,
    Create,
    Update,
    Run,
    Pause,
    Resume,
    Remove,
}

impl ToolAction {
    pub const ALL: [ToolAction; 8] = [
        ToolAction::Time,
        ToolAction::List,
        ToolAction::Create,
        ToolAction::Update,
        ToolAction::Run,
        ToolAction::Pause,
        ToolAction::Resume,
        ToolAction::Remove,
    ];
}

impl McpContract {
    fn validate(&self) -> Result<()> {
        ensure!(!self.protocols.is_empty(), "no MCP protocol versions");
        let mut names = BTreeSet::new();
        let mut actions = BTreeSet::new();
        for tool in &self.tools {
            ensure!(
                names.insert(&tool.name),
                "tool {} is declared twice",
                tool.name
            );
            ensure!(
                actions.insert(tool.action),
                "{:?} is bound to more than one tool",
                tool.action
            );
            ensure!(
                tool.input_schema.is_object(),
                "tool {} has no input schema",
                tool.name
            );
        }
        for action in ToolAction::ALL {
            ensure!(actions.contains(&action), "no tool is bound to {action:?}");
        }
        Ok(())
    }
}

/// `config/contracts/preflight.json`: the private route a managed runtime's hook calls before a
/// native tool runs (`tools/permissions.rs`). It shares the MCP listener and nothing else: its own
/// route, its own credentials and no entry in the MCP tool list.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreflightContract {
    /// The protocol version every request states. Any other version is refused.
    pub version: u32,
    pub scheme: String,
    pub route: String,
    pub authorization_scheme: String,
    /// The variables a hook reads the route's address and its launch's token from.
    pub environment: HookEnvironment,
    pub envelope: PreflightEnvelope,
    pub reasons: PreflightReasons,
    /// What a hook shows the model for each reason a check is denied, by reason word;
    /// `default` for any other.
    pub denials: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookEnvironment {
    pub url: String,
    pub token: String,
}

/// The fields beside a request's own that every request carries.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreflightEnvelope {
    pub version: String,
    pub verb: String,
}

/// Why a hook's call is refused before any rule decided it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreflightReasons {
    /// No turn is streaming, so the call belongs to nothing the owner asked for.
    pub no_active_turn: String,
    /// The engine cannot take the call: it is shutting down, or could not look at the file in time.
    pub unavailable: String,
    /// The engine took the call and did not answer in time.
    pub no_answer: String,
}

impl PreflightContract {
    /// What a hook may ask, in order: when a session opens, before a tool runs and after it.
    pub fn verbs(&self) -> [&'static str; 3] {
        crate::tools::permissions::Verb::ALL.map(crate::tools::permissions::Verb::as_str)
    }

    /// How a report says an allowed call ended: completed, failed.
    pub fn outcomes(&self) -> [&'static str; 2] {
        crate::tools::permissions::Outcome::ALL.map(crate::tools::permissions::Outcome::as_str)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.denials.contains_key("default")
                && self.denials.values().all(|text| !text.trim().is_empty()),
            "every denial has a text, with a default"
        );
        ensure!(
            self.route.starts_with('/') && self.route != MCP.route,
            "the preflight route must be a path of its own"
        );
        ensure!(
            self.envelope.version != self.envelope.verb,
            "the envelope fields must differ"
        );
        let reasons = [
            &self.reasons.no_active_turn,
            &self.reasons.unavailable,
            &self.reasons.no_answer,
        ];
        ensure!(
            reasons.iter().all(|reason| !reason.is_empty())
                && reasons.iter().collect::<BTreeSet<_>>().len() == reasons.len(),
            "the refusal reasons must be distinct words"
        );
        Ok(())
    }
}

/// Ollama's HTTP API as EVY uses it.
#[derive(Debug)]
pub struct OllamaContract {
    pub paths: OllamaPaths,
    pub pull_stream: bool,
    /// The pull progress status that means done.
    pub pull_success: &'static str,
    /// The tag a model name without one means.
    pub implicit_tag: &'static str,
}

#[derive(Debug)]
pub struct OllamaPaths {
    pub version: &'static str,
    pub tags: &'static str,
    pub pull: &'static str,
    pub ps: &'static str,
    /// Native chat, for local intent extraction.
    pub chat: &'static str,
    /// A model's details, including the least Ollama version it runs on.
    pub show: &'static str,
}

pub static OLLAMA: OllamaContract = OllamaContract {
    paths: OllamaPaths {
        version: "/api/version",
        tags: "/api/tags",
        pull: "/api/pull",
        ps: "/api/ps",
        chat: "/api/chat",
        show: "/api/show",
    },
    pull_stream: true,
    pull_success: "success",
    implicit_tag: "latest",
};

#[derive(Debug)]
pub struct SessionsContract {
    /// Prefix of the per-runtime key in the local `settings` table.
    pub identity_setting_prefix: &'static str,
    /// Part of every digest: bump it to invalidate every cached session once.
    pub identity_version: u32,
    /// The roles of an imported transcript, in Pi's session file and Hermes' import alike.
    pub roles: Roles,
}

pub static SESSIONS: SessionsContract = SessionsContract {
    identity_setting_prefix: "runtime_identity.",
    identity_version: 1,
    roles: Roles {
        user: "user",
        assistant: "assistant",
    },
};

#[derive(Debug)]
pub struct RecordsContract {
    /// A record body above this size (serialized JSON bytes) is rejected, so every stored record
    /// fits in one sync frame.
    pub max_body_bytes: usize,
    /// Title of a conversation whose first prompt has no text.
    pub untitled: &'static str,
    /// Ends a title cut short.
    pub truncation_marker: char,
}

pub static RECORDS: RecordsContract = RecordsContract {
    max_body_bytes: 4 * 1024 * 1024,
    untitled: "New chat",
    truncation_marker: '…',
};

/// The sync wire format between hosts.
#[derive(Debug)]
pub struct SyncContract {
    pub alpn: &'static str,
    /// Largest frame accepted, which must hold the largest record body.
    pub max_frame_bytes: usize,
    /// Big-endian `u32` length prefix of every frame.
    pub length_prefix_bytes: usize,
    pub close: SyncClose,
}

#[derive(Debug)]
pub struct SyncClose {
    pub normal: CloseCode,
    pub refused: CloseCode,
    pub error: CloseCode,
}

#[derive(Debug)]
pub struct CloseCode {
    pub code: u32,
    pub reason: &'static str,
}

pub static SYNC: SyncContract = SyncContract {
    alpn: "evy-sync/0",
    max_frame_bytes: 8 * 1024 * 1024,
    length_prefix_bytes: size_of::<u32>(),
    close: SyncClose {
        normal: CloseCode {
            code: 0,
            reason: "done",
        },
        refused: CloseCode {
            code: 1,
            reason: "not allowlisted",
        },
        error: CloseCode {
            code: 2,
            reason: "sync error",
        },
    },
};

// A frame must hold the largest record body, and its length must fit the prefix.
const _: () = assert!(
    SYNC.max_frame_bytes > RECORDS.max_body_bytes && SYNC.max_frame_bytes <= u32::MAX as usize
);

impl SyncContract {
    pub fn alpn(&self) -> &[u8] {
        self.alpn.as_bytes()
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageContract {
    pub pragmas: Vec<(String, String)>,
    pub settings_keys: SettingsKeys,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsKeys {
    /// A runtime id (`RuntimeKind::as_str`).
    pub selected_runtime: String,
    /// JSON array of allowlisted peer host IDs.
    pub name: String,
}

/// `config/contracts/schedule-queries.sql`: rank-sensitive statements, by `-- name:`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleQueries {
    pub upsert_attempt: String,
    pub upsert_run: String,
    pub queued_for_schedule: String,
    pub requested_runs: String,
    pub attempt_open: String,
    pub open_attempts: String,
}

impl ScheduleQueries {
    fn parse(text: &str) -> Result<Self> {
        let mut queries = serde_json::Map::new();
        let mut current: Option<(String, String)> = None;
        for line in text.lines() {
            if let Some(name) = line.strip_prefix("-- name:") {
                if let Some((name, sql)) = current.take() {
                    queries.insert(name, sql.trim().into());
                }
                let name = name.trim().to_owned();
                if queries.contains_key(&name) {
                    bail!("query {name} is defined twice");
                }
                current = Some((name, String::new()));
            } else if let Some((_, sql)) = current.as_mut() {
                sql.push_str(line);
                sql.push('\n');
            }
        }
        if let Some((name, sql)) = current {
            queries.insert(name, sql.trim().into());
        }
        Ok(serde_json::from_value(serde_json::Value::Object(queries))?)
    }

    fn validate(&self) -> Result<()> {
        let queued = format!("rank={}", crate::store::schedules::REQUESTED);
        for (name, sql) in [
            ("schedules.sql", SCHEDULES_SQL),
            ("queued_for_schedule", self.queued_for_schedule.as_str()),
            ("requested_runs", self.requested_runs.as_str()),
        ] {
            ensure!(
                sql.contains(&queued),
                "{name} must spell a queued run as {queued} to use the partial index"
            );
        }
        let active = format!("'{}'", wire_name(&ScheduleStatus::Active));
        ensure!(
            self.requested_runs.contains(&active),
            "requested_runs must filter on the {active} status"
        );
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchedulesContract {
    /// The user text a scheduled turn sends: `{due}` (UTC) and the task `{text}`.
    pub prompt_template: String,
    /// Accepted `start_local` formats, tried in order, in jiff's `strptime` syntax.
    pub start_formats: Vec<String>,
    pub interval_hours: BTreeMap<Frequency, i64>,
    /// Every IANA offset lies strictly inside this bound.
    pub offset_bound_hours: i64,
}

impl SchedulesContract {
    fn validate(&self) -> Result<()> {
        placeholders(&self.prompt_template, &["due", "text"])?;
        ensure!(!self.start_formats.is_empty(), "no start formats");
        for format in &self.start_formats {
            let written = jiff::civil::DateTime::default()
                .strftime(format)
                .to_string();
            ensure!(
                jiff::civil::DateTime::strptime(format, written).is_ok(),
                "start format {format:?} is not one jiff can read back"
            );
        }
        for frequency in Frequency::ALL {
            let step = self.interval_hours.get(&frequency);
            match frequency {
                Frequency::Once => ensure!(step.is_none(), "once has no interval"),
                _ => ensure!(
                    step.is_some_and(|h| *h > 0),
                    "{} needs a positive interval",
                    wire_name(&frequency)
                ),
            }
        }
        ensure!(self.offset_bound_hours > 0, "offset bound must be positive");
        Ok(())
    }

    pub fn prompt(&self, due: &str, text: &str) -> String {
        // The task text goes last, so braces in it are never read as placeholders.
        fill(&self.prompt_template, &[("due", due), ("text", text)])
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimesContract {
    pub labels: BTreeMap<RuntimeKind, String>,
    pub imported_session_prefix: String,
    /// Guidance for an explicit workspace write, prepended only to the live prompt.
    pub workspace_write: String,
    pub tool_history: ToolHistory,
    /// What each runtime's ACP stream and session open show.
    pub streams: BTreeMap<RuntimeKind, StreamFacts>,
}

/// What a runtime's ACP stream and session open show. The engine reads these, never the
/// runtime's name; an adapter states its own ([`crate::runtime::RuntimeAdapter::stream`]).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StreamFacts {
    /// The stream event that shows an occurrence of a call ran, one for each allowed call.
    pub ran: Ran,
    /// The end of a call with an empty id never shows: one still open when the turn ends, with
    /// more starts than checks, ran unchecked.
    pub hides_empty_id_ends: bool,
    /// A session open that dies before the hook attached means the hook did not load.
    pub open_dies_without_hook: bool,
    /// The object a browser tool's result text comes in, when it comes in one.
    pub result_envelope: Option<ResultEnvelope>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ran {
    /// Its start: the runtime starts only what its hook let through.
    Start,
    /// Its completion: the runtime reports every call it ran completed.
    Completion,
}

/// `{"<result>": ...}` or `{"<error>": ...}`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResultEnvelope {
    pub result: String,
    pub error: String,
}

/// How a turn's recorded tool calls read in imported history. The record goes after the owner's
/// request and never into the reply: a model repeats what its earlier replies look like, so a
/// record there comes back as text in place of a tool call.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolHistory {
    /// Appended to the request. `{runtime}` ran the turn; `{calls}` is one line per call.
    pub note: String,
    /// One call: its `{title}` and `{status}`.
    pub call: String,
    /// Follows a call that recorded its `{input}` (JSON).
    pub input: String,
    /// Follows a call that recorded its `{output}` (JSON).
    pub output: String,
    /// Between two calls.
    pub separator: String,
    pub untitled: String,
    pub no_status: String,
}

impl RuntimesContract {
    fn validate(&self) -> Result<()> {
        for kind in RuntimeKind::ALL {
            ensure!(self.labels.contains_key(&kind), "no label for {kind:?}");
            ensure!(
                self.streams.contains_key(&kind),
                "no stream facts for {kind:?}"
            );
        }
        placeholders(&self.workspace_write, &["path"])?;
        let history = &self.tool_history;
        placeholders(&history.note, &["runtime", "calls"])?;
        placeholders(&history.call, &["title", "status"])?;
        placeholders(&history.input, &["input"])?;
        placeholders(&history.output, &["output"])?;
        Ok(())
    }
}

#[derive(Debug)]
pub struct Roles {
    pub user: &'static str,
    pub assistant: &'static str,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DigestId {
    pub input: String,
    /// Leading digest bytes kept (hex encoded).
    pub digest_bytes: usize,
}

impl DigestId {
    fn validate(&self, names: &[&str]) -> Result<()> {
        placeholders(&self.input, names)?;
        ensure!(
            (1..=32).contains(&self.digest_bytes),
            "a SHA-256 digest has 1 to 32 usable bytes"
        );
        Ok(())
    }

    pub fn derive(&self, values: &[(&str, &str)]) -> String {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(fill(&self.input, values).as_bytes());
        HEXLOWER.encode(&digest[..self.digest_bytes])
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PiSessionContract {
    pub version: u32,
    pub entry_types: PiEntryTypes,
    pub content_type: String,
    pub stop_reason: String,
    pub entry_id: PiEntryId,
    /// A user message is stamped this far from its turn's completion.
    pub user_offset_ms: i64,
    pub layout: PiLayout,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PiEntryTypes {
    pub header: String,
    pub model_change: String,
    pub message: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PiEntryId {
    /// `{session_id}` and the entry counter `{n}`.
    pub input: String,
    pub first: u64,
    pub digest_bytes: usize,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PiLayout {
    pub agent_dir: String,
    pub sessions_dir: String,
    /// Session file extension (without the dot).
    pub extension: String,
    pub models: String,
    pub settings: String,
    pub mcp: String,
    pub system_prompt: String,
}

impl PiSessionContract {
    fn validate(&self) -> Result<()> {
        DigestId {
            input: self.entry_id.input.clone(),
            digest_bytes: self.entry_id.digest_bytes,
        }
        .validate(&["session_id", "n"])
    }

    pub fn entry_id(&self, session_id: &str, n: u64) -> String {
        DigestId {
            input: self.entry_id.input.clone(),
            digest_bytes: self.entry_id.digest_bytes,
        }
        .derive(&[("session_id", session_id), ("n", &n.to_string())])
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HermesSessionContract {
    pub source: String,
    /// `{turn_id}` and `{role}`.
    pub message_uid: DigestId,
    pub layout: HermesLayout,
    /// `{profile}` is the managed profile.
    pub acp_command: Vec<String>,
    pub environment: HermesEnvironment,
    /// Python's argument for a script read from stdin.
    pub stdin_script: String,
    pub import: HermesImport,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HermesLayout {
    pub profiles_dir: String,
    pub config: String,
    /// Import file extension (without the dot).
    pub import_extension: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HermesEnvironment {
    pub home: String,
    pub python_path: String,
}

/// The gateway verb the import script calls, passed to it in the import file.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HermesImport {
    pub method: String,
    pub operation: String,
    pub expected_revision: u64,
    /// Receipt field listing the imported session ids.
    pub imported_ids: String,
}

impl HermesSessionContract {
    fn validate(&self) -> Result<()> {
        self.message_uid.validate(&["turn_id", "role"])?;
        ensure!(
            self.acp_command.iter().any(|a| a.contains("{profile}")),
            "acp_command must name the {{profile}}"
        );
        Ok(())
    }
}

/// `config/contracts/permission-features.json`: the ordered classifier inputs and the class order
/// of each of the four heads, shared with `training/permissions/features.py`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PermissionFeaturesContract {
    /// Must equal the version recorded in an exported model bundle.
    pub version: u32,
    pub fields: Vec<FeatureField>,
    pub targets: Vec<FeatureTarget>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FeatureField {
    pub name: String,
    /// Only categorical inputs exist today; deserialising rejects any other type.
    #[serde(rename = "type")]
    pub kind: FeatureKind,
    #[allow(dead_code, reason = "provenance, audited by the training pipeline")]
    pub producer: String,
    pub values: Vec<String>,
    /// The value an absent fact takes. Absent evidence is never the same as verified absence.
    pub missing: String,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum FeatureKind {
    Categorical,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FeatureTarget {
    pub name: String,
    pub classes: Vec<String>,
}

impl PermissionFeaturesContract {
    fn validate(&self) -> Result<()> {
        let mut names = BTreeSet::new();
        for field in &self.fields {
            ensure!(names.insert(&field.name), "{} is repeated", field.name);
            let values: BTreeSet<_> = field.values.iter().collect();
            ensure!(
                values.len() == field.values.len(),
                "{} repeats a value",
                field.name
            );
            ensure!(
                values.contains(&field.missing),
                "{} cannot represent a missing fact",
                field.name
            );
        }
        let mut targets = BTreeSet::new();
        for target in &self.targets {
            ensure!(targets.insert(&target.name), "{} is repeated", target.name);
            let classes: BTreeSet<_> = target.classes.iter().collect();
            ensure!(
                !classes.is_empty() && classes.len() == target.classes.len(),
                "{} has no classes or repeats one",
                target.name
            );
        }
        Ok(())
    }
}

/// `config/contracts/intent.json`: the versioned prompt and response schema of local intent
/// extraction. The schema is sent to Ollama as is, so it must name exactly the kinds, verbs and
/// terms the host understands.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct IntentContract {
    pub prompt_version: String,
    pub schema_version: String,
    pub stream: bool,
    pub think: bool,
    pub options: IntentOptions,
    pub roles: IntentRoles,
    /// The system prompt, one line per entry.
    pub system: Vec<String>,
    pub user: IntentUser,
    /// The unresolved choice reported when the owner's message does not fit the budget.
    pub over_budget: String,
    /// The JSON schema of a reply, sent as Ollama's `format`.
    pub schema: serde_json::Value,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct IntentOptions {
    pub temperature: f64,
    /// Context the model is loaded with: a request that could exceed it is never sent.
    pub num_ctx: u64,
    /// Most tokens of one reply.
    pub num_predict: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct IntentRoles {
    pub system: String,
    pub user: String,
}

/// How the user turn is laid out: the owner's message, what the owner quoted, and the trusted
/// selections, as sections joined by `separator`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct IntentUser {
    pub separator: String,
    pub message: String,
    pub quoted: String,
    pub quoted_item: String,
    pub selections: String,
    pub selection: String,
    /// A selected offer: its label and that its terms are settled, never the terms themselves.
    /// Shown an amount, the model copies it into constraints as if the owner had set it.
    pub selection_terms: String,
    /// An empty list.
    pub none: String,
}

/// What intent extraction and page naming each send the local model: a fresh, tool-free chat
/// with the contract's system prompt and reply schema. The two contracts stay apart.
pub(crate) struct Chat<'a> {
    pub roles: &'a IntentRoles,
    pub system: &'a [String],
    pub stream: bool,
    pub think: bool,
    pub schema: &'a serde_json::Value,
    pub options: &'a IntentOptions,
}

impl Chat<'_> {
    /// What both contracts hold to, with their `versions`; `task` names the call in errors.
    fn validate(&self, task: &str, versions: [&str; 2]) -> Result<()> {
        ensure!(
            versions.iter().all(|version| !version.trim().is_empty()),
            "the prompt and schema need versions"
        );
        ensure!(!self.stream, "{task} must not stream");
        ensure!(
            self.options.temperature == 0.0,
            "{task} must run at temperature zero"
        );
        ensure!(
            self.options.num_predict > 0 && self.options.num_predict < self.options.num_ctx,
            "a reply must fit the context"
        );
        ensure!(!self.system.is_empty(), "no system prompt");
        Ok(())
    }

    fn schema_enum(&self, pointer: &str) -> Result<BTreeSet<String>> {
        let values = self.schema.pointer(pointer).and_then(|v| v.as_array());
        let Some(values) = values else {
            bail!("the schema has no enum at {pointer}");
        };
        values
            .iter()
            .map(|v| v.as_str().map(str::to_owned))
            .collect::<Option<_>>()
            .ok_or_else(|| anyhow::anyhow!("the schema enum at {pointer} is not strings"))
    }
}

impl IntentContract {
    pub(crate) fn chat(&self) -> Chat<'_> {
        Chat {
            roles: &self.roles,
            system: &self.system,
            stream: self.stream,
            think: self.think,
            schema: &self.schema,
            options: &self.options,
        }
    }

    fn validate(&self) -> Result<()> {
        let chat = self.chat();
        chat.validate("extraction", [&self.prompt_version, &self.schema_version])?;
        ensure!(!self.over_budget.trim().is_empty(), "over_budget is empty");
        let u = &self.user;
        placeholders(&u.message, &["text"])?;
        placeholders(&u.quoted_item, &["text"])?;
        placeholders(&u.quoted, &["items"])?;
        placeholders(&u.selections, &["items"])?;
        placeholders(&u.selection, &["label"])?;
        placeholders(&u.selection_terms, &["label"])?;
        let request = "/properties/requests/items/properties";
        let kinds = chat.schema_enum(&format!("{request}/kind/enum"))?;
        ensure!(
            kinds == Kind::ALL.iter().map(wire_name).collect(),
            "the intent schema must offer exactly the permission kinds"
        );
        let verbs = chat.schema_enum(&format!("{request}/operation/enum"))?;
        ensure!(
            verbs.iter().eq(PERMISSIONS.intent.operations.keys()),
            "the intent schema must offer exactly the verbs of permissions.json"
        );
        let terms = chat.schema_enum("/properties/constraints/items/properties/term/enum")?;
        ensure!(
            terms == Term::ALL.iter().map(wire_name).collect(),
            "the intent schema must offer exactly the constraint terms"
        );
        Ok(())
    }
}

/// `config/contracts/page-subject.json`: the versioned prompt and response schema with which
/// the local model names what a web page is about, from its address and title. The schema
/// offers exactly the permission categories and the unknown word.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PageSubjectContract {
    pub prompt_version: String,
    pub schema_version: String,
    pub stream: bool,
    pub think: bool,
    /// The context is intent extraction's, so naming never reloads the shared model.
    #[serde(deserialize_with = "naming_options")]
    pub options: IntentOptions,
    pub roles: IntentRoles,
    /// The system prompt, one line per entry.
    pub system: Vec<String>,
    pub user: PageSubjectUser,
    /// The JSON schema of a reply, sent as Ollama's `format`.
    pub schema: serde_json::Value,
}

fn naming_options<'de, D: serde::Deserializer<'de>>(d: D) -> Result<IntentOptions, D::Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Own {
        temperature: f64,
        num_predict: u64,
    }
    let own = Own::deserialize(d)?;
    Ok(IntentOptions {
        temperature: own.temperature,
        num_ctx: INTENT.options.num_ctx,
        num_predict: own.num_predict,
    })
}

/// How the user turn is laid out: the address line, then the title line.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PageSubjectUser {
    pub address: String,
    pub title: String,
    pub no_title: String,
    pub separator: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PageSubjectReply {
    pub subject: String,
}

impl PageSubjectContract {
    pub(crate) fn chat(&self) -> Chat<'_> {
        Chat {
            roles: &self.roles,
            system: &self.system,
            stream: self.stream,
            think: self.think,
            schema: &self.schema,
            options: &self.options,
        }
    }

    pub(crate) fn subjects(&self) -> BTreeSet<String> {
        let vocabulary = &PERMISSIONS.vocabulary;
        (vocabulary.categories.iter())
            .chain([&vocabulary.unknown_category])
            .cloned()
            .collect()
    }

    fn validate(&self) -> Result<()> {
        let chat = self.chat();
        chat.validate("naming", [&self.prompt_version, &self.schema_version])?;
        placeholders(&self.user.address, &["address"])?;
        placeholders(&self.user.title, &["title"])?;
        ensure!(
            chat.schema_enum("/properties/subject/enum")? == self.subjects(),
            "the page subject schema must offer exactly the categories and the unknown word"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contracts_parse_and_validate() {
        force_all();
    }

    fn permissions_json() -> serde_json::Value {
        serde_json::from_str(resource!("permissions.json").1).unwrap()
    }

    #[test]
    fn contracts_permissions_table_is_complete_and_strict() {
        type Change<'a> = Box<dyn Fn(&mut serde_json::Value) + 'a>;
        let edit = |change: &dyn Fn(&mut serde_json::Value)| -> Result<()> {
            let mut v = permissions_json();
            change(&mut v);
            serde_json::from_value::<PermissionsContract>(v)?.validate()
        };
        edit(&|_| {}).unwrap();
        let effect = wire_name(&EffectKind::Delete);
        let unknown = PERMISSIONS.vocabulary.unknown_category.clone();
        let resource = PERMISSIONS.resources.keys().next().unwrap().clone();
        let reason = wire_name(&Reason::OwnerProhibited);
        let cases: Vec<(&str, Change)> = vec![
            (
                "missing effect",
                Box::new(|v| {
                    v["effects"].as_object_mut().unwrap().remove(&effect);
                }),
            ),
            (
                "unknown effect",
                Box::new(|v| v["effects"]["teleport"] = v["effects"][&effect].clone()),
            ),
            (
                "rated unknown effect",
                Box::new(|v| {
                    let rated = v["effects"][&effect].clone();
                    v["effects"][wire_name(&EffectKind::Unknown)] = rated;
                }),
            ),
            (
                "falling risk",
                Box::new(|v| v["effects"][&effect]["high"]["risk"] = wire_name(&Risk::Low).into()),
            ),
            (
                "uncategorised resource",
                Box::new(|v| v["resources"][&resource]["category"] = unknown.clone().into()),
            ),
            (
                "rated unknown audience",
                Box::new(|v| {
                    let rated = v["audiences"][wire_name(&Audience::New)].clone();
                    v["audiences"][wire_name(&Audience::Unknown)] = rated;
                }),
            ),
            (
                "renamed reason",
                Box::new(|v| v["vocabulary"]["reasons"][0] = "because".into()),
            ),
            (
                "dropped reason",
                Box::new(|v| {
                    let reasons = v["vocabulary"]["reasons"].as_array_mut().unwrap();
                    reasons.retain(|r| r != &serde_json::Value::from(reason.clone()));
                }),
            ),
            ("extra field", Box::new(|v| v["surprise"] = true.into())),
        ];
        for (what, change) in cases {
            assert!(edit(&*change).is_err(), "{what} was accepted");
        }
    }

    fn mcp_json() -> serde_json::Value {
        serde_json::from_str(resource!("mcp.json").1).unwrap()
    }

    #[test]
    fn every_tool_handler_is_declared_exactly_once() {
        let missing = {
            let mut v = mcp_json();
            v["tools"].as_array_mut().unwrap().pop();
            serde_json::from_value::<McpContract>(v).unwrap()
        };
        assert!(missing.validate().unwrap_err().to_string().contains("Run"));

        let duplicated = {
            let mut v = mcp_json();
            v["tools"][1]["action"] = "time".into();
            serde_json::from_value::<McpContract>(v).unwrap()
        };
        let err = duplicated.validate().unwrap_err().to_string();
        assert!(err.contains("more than one"), "{err}");

        let mut unknown = mcp_json();
        unknown["tools"][0]["action"] = "launch".into();
        assert!(serde_json::from_value::<McpContract>(unknown).is_err());
    }

    #[test]
    fn named_queries_reject_unknown_missing_and_repeated_names() {
        let text = resource!("schedule-queries.sql").1;
        assert!(ScheduleQueries::parse(text).is_ok());
        let extra = format!("{text}\n-- name: surprise\nSELECT 1\n");
        assert!(ScheduleQueries::parse(&extra).is_err());
        let repeated = format!("{text}\n-- name: open_attempts\nSELECT 1\n");
        assert!(ScheduleQueries::parse(&repeated).is_err());
        let missing = text.replace("-- name: open_attempts", "-- open attempts");
        assert!(ScheduleQueries::parse(&missing).is_err());
    }

    #[test]
    fn queued_runs_share_the_index_predicate() {
        let mut queries = ScheduleQueries::parse(resource!("schedule-queries.sql").1).unwrap();
        queries.requested_runs = queries.requested_runs.replace("rank=0", "rank<1");
        assert!(queries.validate().is_err());
    }

    #[test]
    fn templates_fill_in_order() {
        assert_eq!(
            SCHEDULES.prompt("2026-01-01T00:00:00.000Z", "say {due}"),
            "[EVY scheduled run, due 2026-01-01T00:00:00.000Z]\n\nsay {due}"
        );
    }
}
