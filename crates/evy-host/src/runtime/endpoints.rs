//! Where a launch's runtime reaches EVY, each with that launch's credential: the MCP endpoint its
//! model's tools use, and the endpoint its hook asks. Both are made for one launch and revoked with
//! it.

use std::fmt;

use evy_contracts::{MCP, PREFLIGHT};

/// A loopback address and the token it takes. `Debug` leaves the token out.
#[derive(Clone, PartialEq, Eq)]
struct Credential {
    url: String,
    token: String,
}

impl Credential {
    fn new(url: impl Into<String>, token: impl Into<String>) -> Self {
        Credential {
            url: url.into(),
            token: token.into(),
        }
    }

    fn authorization(&self, scheme: &str) -> String {
        format!("{scheme} {}", self.token)
    }

    /// The values at these JSON pointers in `config/fixtures/host/tools.json`.
    #[cfg(test)]
    fn fixture(url: &str, token: &str) -> Self {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../../../config/fixtures/host/tools.json"))
                .expect("tools fixture");
        let text = |pointer: &str| {
            (fixture.pointer(pointer).and_then(serde_json::Value::as_str))
                .unwrap_or_else(|| panic!("no {pointer} in the tools fixture"))
        };
        Self::new(text(url), text(token))
    }
}

impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credential")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

/// What one launch is given to reach EVY.
#[derive(Clone, Debug)]
pub struct LaunchEndpoints {
    pub hook: HookEndpoint,
    /// `None`: the agent runs for a test that has no tools of EVY's.
    pub tools: Option<ToolEndpoint>,
}

impl From<HookEndpoint> for LaunchEndpoints {
    fn from(hook: HookEndpoint) -> Self {
        LaunchEndpoints { hook, tools: None }
    }
}

/// Where a launch's hook asks, with this launch's token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookEndpoint(Credential);

impl HookEndpoint {
    pub fn new(url: impl Into<String>, token: impl Into<String>) -> Self {
        HookEndpoint(Credential::new(url, token))
    }

    pub fn url(&self) -> &str {
        &self.0.url
    }

    pub fn token(&self) -> &str {
        &self.0.token
    }

    pub(crate) fn env(&self) -> [(String, String); 2] {
        let names = &PREFLIGHT.environment;
        [
            (names.url.clone(), self.0.url.clone()),
            (names.token.clone(), self.0.token.clone()),
        ]
    }

    /// [`Self::env`] of `hook`, if any, as a launch's environment takes it.
    pub(crate) fn launch_env(
        hook: Option<&Self>,
    ) -> impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)> {
        (hook.into_iter())
            .flat_map(HookEndpoint::env)
            .map(|(name, value)| (name.into(), value.into()))
    }

    pub fn authorization(&self) -> String {
        self.0.authorization(&PREFLIGHT.authorization_scheme)
    }

    /// The endpoint in `config/fixtures/host/tools.json` (profile tests).
    #[cfg(test)]
    pub(crate) fn fixture() -> Self {
        HookEndpoint(Credential::fixture(
            "/permissions/url",
            "/permissions/token",
        ))
    }
}

/// The address of Google's MCP server `name`, from that of EVY's own tools.
pub(crate) fn below(tools: &str, name: &str) -> String {
    format!("{tools}/{name}")
}

/// Where a launch's model calls EVY's own tools, with this launch's token.
#[derive(Clone, Debug)]
pub struct ToolEndpoint(Credential);

impl ToolEndpoint {
    pub(crate) fn new(url: impl Into<String>, token: impl Into<String>) -> Self {
        ToolEndpoint(Credential::new(url, token))
    }

    /// What a profile written before any launch names: it has the server's entry, which opens
    /// nothing until a launch fills it in.
    pub(crate) fn unissued() -> Self {
        Self::new("", "")
    }

    pub fn url(&self) -> &str {
        &self.0.url
    }

    /// Where the same token reaches Google's MCP server `name`.
    pub(crate) fn server_url(&self, name: &str) -> String {
        below(self.url(), name)
    }

    pub fn authorization(&self) -> String {
        self.0.authorization(&MCP.authorization_scheme)
    }

    pub(crate) fn server_name(&self) -> &str {
        &MCP.server_name
    }

    /// The endpoint in `config/fixtures/host/tools.json` (profile tests).
    #[cfg(test)]
    pub(crate) fn fixture() -> Self {
        ToolEndpoint(Credential::fixture("/url", "/tokens/current"))
    }

    #[cfg(test)]
    pub(crate) fn rotated_fixture() -> Self {
        ToolEndpoint(Credential::fixture("/url", "/tokens/rotated"))
    }
}
