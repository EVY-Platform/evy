//! The MCP servers in Hermes' profile that EVY serves.

use serde_json::{Value, json};

use crate::runtime::endpoints::below;
use crate::runtime::native_tools;

/// Hermes' entry of EVY's own tools, or of Google's server `google`, which EVY has below them. The
/// address and the token are other ones at every start of the host, so they are in the profile's `.env`
/// ([`hermes_env`](super::hermes_env)) and `config.yaml` stays the same.
pub(super) fn hermes_http_server(google: Option<&str>) -> Value {
    let names = &native_tools::hermes().tools_env;
    let tools = format!("${{{}}}", names.url);
    json!({
        "url": google.map_or_else(|| tools.clone(), |name| below(&tools, name)),
        "headers": {"Authorization": format!("${{{}}}", names.authorization)},
    })
}
