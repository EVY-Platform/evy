//! Google's MCP servers in the profiles, which have them while an account is connected. Each is reached
//! through EVY, which holds the sign-in: the entries have EVY's address and this launch's token.

use std::sync::LazyLock;

use serde_json::{Map, Value, json};

use super::pi_mcp::{PiMcp, pi_server_name};
use crate::config::google::{GOOGLE, Server};
use crate::runtime::endpoints::{ToolEndpoint, below};
use crate::runtime::native_tools;

/// The servers' names in the profiles.
pub(crate) static NAMES: LazyLock<Vec<String>> =
    LazyLock::new(|| GOOGLE.servers.keys().cloned().collect());

/// Those names as Pi's adapter needs them.
pub(crate) static PI_NAMES: LazyLock<Vec<String>> =
    LazyLock::new(|| NAMES.iter().map(|name| pi_server_name(name)).collect());

/// `mcpServers` of Pi's profile. The model is shown the tools of `config/google.json` alone.
pub(super) fn pi_servers(tools: &ToolEndpoint, template: &PiMcp) -> Map<String, Value> {
    let entry = |(name, server): (&String, &Server)| {
        let mut entry = template.server(&server.tools);
        entry["url"] = json!(tools.server_url(name));
        entry["headers"] = json!({"Authorization": tools.authorization()});
        entry["protocolVersion"] = json!(GOOGLE.protocol);
        (pi_server_name(name), entry)
    };
    GOOGLE.servers.iter().map(entry).collect()
}

/// `mcp_servers` of Hermes' profile, which refer to the same lines of its `.env` as the entry of EVY's
/// own tools does. A question of Google's stays open for `wait` seconds.
pub(crate) fn hermes_servers(wait: u64) -> Map<String, Value> {
    let names = &native_tools::hermes().tools_env;
    let url = format!("${{{}}}", names.url);
    let entry = |(name, server): (&String, &Server)| {
        let entry = json!({
            "url": below(&url, name),
            "headers": {"Authorization": format!("${{{}}}", names.authorization)},
            "protocol": GOOGLE.protocol,
            "tools": {"include": server.tools, "resources": false, "prompts": false},
            "elicitation": {"enabled": true, "timeout": wait},
        });
        (name.clone(), entry)
    };
    GOOGLE.servers.iter().map(entry).collect()
}
