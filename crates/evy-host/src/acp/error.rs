//! The errors an agent answers requests with.

use std::fmt;

use evy_contracts::runtime_names::Feature;
use evy_contracts::{ACP, RPC};
use serde_json::Value;

#[derive(Debug, Clone)]
pub(super) struct RpcError {
    code: i64,
    message: String,
    data: Option<Value>,
}

impl RpcError {
    /// The error of a response, if it is one.
    pub(super) fn of(response: &Value) -> Option<RpcError> {
        let error = response.get("error").filter(|error| !error.is_null())?;
        Some(RpcError {
            code: error.get("code").and_then(Value::as_i64).unwrap_or(0),
            message: error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown error")
                .to_owned(),
            data: error.get("data").cloned().filter(|d| !d.is_null()),
        })
    }
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (code {})", self.message, self.code)?;
        if let Some(data) = &self.data {
            write!(f, ": {data}")?;
        }
        Ok(())
    }
}

/// The agent answered a request with an error.
#[derive(Debug)]
pub struct AgentError {
    pub(super) method: String,
    pub(super) error: RpcError,
}

impl AgentError {
    /// The agent failed inside, rather than refusing the request.
    pub fn is_internal(&self) -> bool {
        self.error.code == RPC.codes.internal_error
    }
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} failed: {}", self.method, self.error)
    }
}

impl std::error::Error for AgentError {}

/// The installed agent is not the build EVY needs, so only another install can help.
#[derive(Clone, Debug)]
pub struct UnfitInstall {
    /// The agent, as it names itself.
    pub agent: String,
    pub why: Unfit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unfit {
    /// It speaks this version of the protocol and not EVY's.
    Protocol(u32),
    /// It does not advertise a feature EVY needs of its runtime.
    Lacks(Feature),
}

impl fmt::Display for UnfitInstall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let UnfitInstall { agent, why } = self;
        match why {
            Unfit::Protocol(version) => write!(
                f,
                "{agent} speaks ACP protocol version {version}, EVY needs {}",
                ACP.protocol_version
            ),
            Unfit::Lacks(feature) => write!(
                f,
                "{agent} did not advertise {}, which EVY requires",
                feature.as_str()
            ),
        }
    }
}

impl std::error::Error for UnfitInstall {}
