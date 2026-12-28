//! Google's MCP servers in the profiles, which have them while an account is connected. Each is reached
//! through EVY, which holds the sign-in: the entries have EVY's address and this launch's token.

use serde_json::{Map, Value, json};

use super::hermes_mcp::hermes_http_server;
use super::pi_mcp::{PiMcp, pi_server_name};
use crate::config::google::{GOOGLE, Server};
use crate::runtime::endpoints::ToolEndpoint;

/// `mcpServers` of Pi's profile. The model is shown the tools of `config/google.json` alone.
pub(super) fn pi_servers(tools: &ToolEndpoint, template: &PiMcp) -> Map<String, Value> {
    let entry = |(name, server): (&String, &Server)| {
        let (url, authorization) = (tools.server_url(name), tools.authorization());
        let mut entry = template.http_server(&url, &authorization, &server.tools);
        entry["protocolVersion"] = json!(GOOGLE.protocol);
        (pi_server_name(name), entry)
    };
    GOOGLE.servers.iter().map(entry).collect()
}

/// `mcp_servers` of Hermes' profile. A question of Google's stays open for `wait` seconds.
pub(super) fn hermes_servers(wait: u64) -> impl Iterator<Item = (String, Value)> {
    let entry = move |(name, server): (&'static String, &'static Server)| {
        let mut entry = hermes_http_server(Some(name));
        entry["protocol"] = json!(GOOGLE.protocol);
        entry["tools"] = json!({"include": server.tools, "resources": false, "prompts": false});
        entry["elicitation"] = json!({"enabled": true, "timeout": wait});
        (name.clone(), entry)
    };
    GOOGLE.servers.iter().map(entry)
}
