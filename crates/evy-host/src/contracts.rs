//! Fixed protocol and storage contracts: values that must be identical on every machine (wire
//! identifiers, error codes, frame bounds, record and session formats, SQL schema). None is an
//! environment setting.
//!
//! A contract only Rust reads is a typed static here (`RPC`, `ACP`, `SYNC`, `RECORDS`,
//! `SESSIONS`, `OLLAMA`, `FILES`), and an enum's wire names are written once in `wire_enum!`.
//! A contract something else reads too (the hooks, the training scripts, SQL, owner-facing
//! text) stays a file under `config/contracts/`, embedded at compile time, parsed strictly and
//! validated once. `force_all` loads every one, so a malformed resource fails `cargo test`
//! before it can ship.
//!
//! This module imports nothing else of the crate, so any part may use it. A contract with one
//! user is with that user instead: the engine keeps the permission and intent contracts,
//! [`crate::runtime_names`] what the runtimes are called.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use anyhow::{Result, bail, ensure};
use data_encoding::HEXLOWER;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

macro_rules! resource {
    ($file:literal) => {
        (
            concat!("config/contracts/", $file),
            include_str!(concat!("../../../config/contracts/", $file)),
        )
    };
}

/// Parse one embedded resource. Panics with the resource name: only a broken build can fail.
pub(crate) fn embedded<T: DeserializeOwned>(name: &str, text: &str) -> T {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("packaged {name} is invalid: {e}"))
}

/// Parse and validate one embedded contract. Panics with its name: only a broken build can fail.
pub(crate) fn load<T: DeserializeOwned>(
    (name, text): (&str, &str),
    validate: fn(&T) -> Result<()>,
) -> T {
    let value: T = embedded(name, text);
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
pub static PI_SESSION: LazyLock<PiSessionContract> =
    LazyLock::new(|| load(resource!("pi-session.json"), PiSessionContract::validate));
pub static HERMES_SESSION: LazyLock<HermesSessionContract> = LazyLock::new(|| {
    load(
        resource!("hermes-session.json"),
        HermesSessionContract::validate,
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
    LazyLock::force(&crate::runtime_names::RUNTIMES);
    LazyLock::force(&PI_SESSION);
    LazyLock::force(&HERMES_SESSION);
    LazyLock::force(&SCHEDULE_QUERIES);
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

pub(crate) fn placeholders(template: &str, names: &[&str]) -> Result<()> {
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
    pub scheme: String,
    pub route: String,
    pub authorization_scheme: String,
    /// The variables a hook reads the route's address and its launch's token from.
    pub environment: HookEnvironment,
    pub envelope: PreflightEnvelope,
    /// What a hook shows the model for each of EVY's own reasons to deny a check, by its word
    /// ([`Denial`]); `default` for any other.
    pub denials: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookEnvironment {
    pub url: String,
    pub token: String,
}

/// The field beside a request's own that every request carries.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreflightEnvelope {
    pub verb: String,
}

impl PreflightContract {
    /// What a hook may ask, in order: when a session opens, before a tool runs and after it.
    #[cfg(feature = "test-support")]
    pub fn verbs(&self) -> [&'static str; 3] {
        Verb::ALL.map(Verb::as_str)
    }

    /// How a report says an allowed call ended: completed, failed.
    #[cfg(feature = "test-support")]
    pub fn outcomes(&self) -> [&'static str; 2] {
        Outcome::ALL.map(Outcome::as_str)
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
        let words = (Denial::ALL.iter())
            .map(|denial| denial.as_str())
            .chain(["default"]);
        ensure!(
            self.denials
                .keys()
                .map(String::as_str)
                .eq(words.collect::<BTreeSet<_>>()),
            "the denials must name exactly EVY's own reasons and a default"
        );
        Ok(())
    }
}

wire_enum! {
    /// What a hook asks the route for.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Verb {
        Attach => "attach",
        Check => "check",
        Report => "report",
    }
}

wire_enum! {
    /// How a hook reports that an allowed call ended.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Outcome {
        Completed => "completed",
        Failed => "failed",
    }
}

wire_enum! {
    /// A reason of EVY's own to deny a check. `preflight.json`'s `denials` holds the text a hook
    /// shows the model for each of these words, and for nothing else but its default.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Denial {
        Declined => "declined",
        Expired => "expired",
        Cancelled => "cancelled",
        TooManyQuestions => "too_many_questions",
        /// No turn is streaming, so the call belongs to nothing the owner asked for.
        NoActiveTurn => "no_active_turn",
        /// The engine cannot take the call, or could not look at its file in time.
        Unavailable => "unavailable",
        /// The engine took the call and did not answer in time.
        NoAnswer => "no_answer",
        /// A tool outside the enabled groups, the browser and EVY's own.
        NotEnabled => "not_enabled",
        /// A session EVY did not open on this launch.
        UnknownSession => "unknown_session",
        /// An empty tool call id, or one already checked this turn.
        RepeatedCall => "repeated_call",
        /// The path no longer leads to the target EVY checked, or the target changed.
        Changed => "changed",
        /// A change to EVY's own folder.
        Protected => "protected",
        /// An argument no checked path binds.
        Unbound => "unbound",
        /// A path that is not absolute, on a runtime whose folder for it EVY does not know.
        RelativePath => "relative_path",
        /// A path the runtime and the file system resolve to different files.
        AmbiguousPath => "ambiguous_path",
        StoreUnavailable => "store_unavailable",
    }
}

/// What a hook shows the model for the reason word `reason`.
pub fn denial(reason: &str) -> String {
    let denials = &PREFLIGHT.denials;
    match denials.get(reason) {
        Some(text) => text.clone(),
        None => format!("{} ({reason})", denials["default"]),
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
    /// The roles of an imported transcript, in Pi's session file and Hermes' import alike.
    pub roles: Roles,
}

pub static SESSIONS: SessionsContract = SessionsContract {
    identity_setting_prefix: "runtime_identity.",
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
    pub selected_runtime: String,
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
        let queued = format!("rank={REQUESTED}");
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

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Frequency {
    Once,
    Hourly,
    Daily,
    Weekly,
}

impl Frequency {
    pub const ALL: [Frequency; 4] = [
        Frequency::Once,
        Frequency::Hourly,
        Frequency::Daily,
        Frequency::Weekly,
    ];
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ScheduleStatus {
    Active,
    Paused,
    Removed,
}

/// The rank of a queued request. schedules.sql and schedule-queries.sql spell it as the literal
/// `rank=0` so they can use the partial index.
pub(crate) const REQUESTED: u8 = 0;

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contracts_parse_and_validate() {
        force_all();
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
