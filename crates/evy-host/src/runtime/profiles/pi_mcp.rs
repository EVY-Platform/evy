//! The MCP servers in Pi's profile, in the form `pi-mcp-adapter` reads.

use serde::Deserialize;
use serde_json::{Map, Value, json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PiMcp {
    /// How `pi-mcp-adapter` works for every server.
    pub settings: Map<String, Value>,
    /// What each server's entry has besides where the server is.
    pub server: Map<String, Value>,
    /// What the browser's has besides that.
    pub browser: Map<String, Value>,
}

impl PiMcp {
    /// The entry of a server. The model sees only `tools`, when there are any.
    pub(super) fn server(&self, tools: &[String]) -> Value {
        let mut server = Value::Object(self.server.clone());
        if !tools.is_empty() {
            server["includeTools"] = json!(tools);
        }
        server
    }

    /// The entry of a server that Pi reaches at `url`.
    pub(super) fn http_server(&self, url: &str, authorization: &str, tools: &[String]) -> Value {
        let mut server = self.server(tools);
        server["url"] = json!(url);
        server["headers"] = json!({"Authorization": authorization});
        server
    }
}

/// What the server `name` is called in Pi's profile, so that Pi names its tools as every runtime does
/// ([`mcp_tool_name`](evy_contracts::runtime_names::mcp_tool_name)).
///
/// WORKAROUND(docs/upstream/pi-mcp-adapter.md): the adapter keeps a `-` of the server's name, and puts
/// one `_` between that name and the tool's.
pub(crate) fn pi_server_name(name: &str) -> String {
    format!("{}_", name.replace('-', "_"))
}
