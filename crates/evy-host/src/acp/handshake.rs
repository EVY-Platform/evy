//! `initialize`: what EVY says about itself, what the agent answers, and what EVY then uses of it.

use agent_client_protocol_schema::ProtocolVersion;
use agent_client_protocol_schema::v1::{ClientCapabilities, Implementation, InitializeRequest};
use anyhow::{Result, anyhow};
use evy_contracts::runtime_names::Feature;
use evy_contracts::{ACP, APP_VERSION};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::error::{Unfit, UnfitInstall};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentInfo {
    /// `agentInfo.name` (empty if the agent sent none).
    pub name: String,
    /// `agentInfo.version` (empty if the agent sent none).
    pub version: String,
    pub protocol_version: u32,
    /// `agentCapabilities` as sent on the wire (e.g. `loadSession`, `sessionCapabilities`).
    pub capabilities: Value,
    /// The features the agent says it has. EVY uses those the contract gives its runtime
    /// (`RuntimeKind::features`).
    pub advertised: Vec<Feature>,
}

impl AgentInfo {
    /// Whether this agent, started as `program`, is one EVY can use when it `needs` those features.
    pub(super) fn fits(&self, needs: &[Feature], program: &str) -> Result<(), UnfitInstall> {
        let why = if self.protocol_version == u32::from(ACP.protocol_version) {
            let missing = needs.iter().find(|f| !self.advertised.contains(f));
            missing.map(|feature| Unfit::Lacks(*feature))
        } else {
            Some(Unfit::Protocol(self.protocol_version))
        };
        let Some(why) = why else {
            return Ok(());
        };
        let agent = if self.name.is_empty() {
            program
        } else {
            &self.name
        };
        Err(UnfitInstall {
            agent: agent.to_owned(),
            why,
        })
    }

    /// The features the agent advertises that EVY does not use, when it uses `needs`.
    pub fn unused(&self, needs: &[Feature]) -> Vec<Feature> {
        let advertised = self.advertised.iter().copied();
        advertised.filter(|f| !needs.contains(f)).collect()
    }
}

pub(super) fn initialize_request() -> InitializeRequest {
    InitializeRequest::new(ProtocolVersion::from(ACP.protocol_version))
        .client_capabilities(ClientCapabilities::default())
        .client_info(Implementation::new(ACP.client_name, APP_VERSION))
}

pub(super) fn parse_initialize(result: &Value) -> Result<AgentInfo> {
    let protocol_version = result
        .get("protocolVersion")
        .and_then(Value::as_u64)
        .ok_or_else(|| anyhow!("initialize result has no protocolVersion: {result}"))?;
    let agent_info = result.get("agentInfo");
    let field = |name: &str| {
        agent_info
            .and_then(|i| i.get(name))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    Ok(AgentInfo {
        name: field("name"),
        version: field("version"),
        protocol_version: u32::try_from(protocol_version).unwrap_or(u32::MAX),
        capabilities: result
            .get("agentCapabilities")
            .cloned()
            .unwrap_or_else(|| json!({})),
        advertised: (Feature::ALL.into_iter())
            .filter(|feature| advertises(result, *feature))
            .collect(),
    })
}

/// Whether the `initialize` result says the agent has `feature`.
fn advertises(result: &Value, feature: Feature) -> bool {
    let capabilities = &result["agentCapabilities"];
    match feature {
        Feature::Steering => result["_meta"]["steering"]["supported"] == true,
        Feature::SessionClose => !capabilities["sessionCapabilities"]["close"].is_null(),
        Feature::SessionLoad => capabilities["loadSession"] == true,
    }
}
