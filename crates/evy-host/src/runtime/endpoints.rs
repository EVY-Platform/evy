//! Where a launch's runtime reaches EVY, each with that launch's credential: the MCP endpoint its
//! model's tools use, and the endpoint its hook asks.

use std::fmt;

use crate::contracts::{MCP, PREFLIGHT};

/// Where a launch's hook asks, with this launch's token.
#[derive(Clone, PartialEq, Eq)]
pub struct HookEndpoint {
    url: String,
    token: String,
}

impl HookEndpoint {
    pub fn new(url: impl Into<String>, token: impl Into<String>) -> Self {
        HookEndpoint {
            url: url.into(),
            token: token.into(),
        }
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub(crate) fn env(&self) -> [(String, String); 2] {
        let names = &PREFLIGHT.environment;
        [
            (names.url.clone(), self.url.clone()),
            (names.token.clone(), self.token.clone()),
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
        format!("{} {}", PREFLIGHT.authorization_scheme, self.token)
    }

    /// The endpoint in `config/fixtures/host/tools.json` (profile tests).
    #[cfg(test)]
    pub(crate) fn fixture() -> Self {
        let f: serde_json::Value =
            serde_json::from_str(include_str!("../../../../config/fixtures/host/tools.json"))
                .expect("tools fixture");
        let f = &f["permissions"];
        Self::new(
            f["url"].as_str().expect("fixture url"),
            f["token"].as_str().expect("fixture token"),
        )
    }
}

impl fmt::Debug for HookEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HookEndpoint")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub(crate) struct ToolEndpoint {
    url: String,
    token: String,
}

impl ToolEndpoint {
    pub(crate) fn new(url: impl Into<String>, token: impl Into<String>) -> Self {
        ToolEndpoint {
            url: url.into(),
            token: token.into(),
        }
    }

    pub(crate) fn url(&self) -> &str {
        &self.url
    }

    pub(crate) fn authorization(&self) -> String {
        format!("{} {}", MCP.authorization_scheme, self.token)
    }

    pub(crate) fn server_name(&self) -> &str {
        &MCP.server_name
    }

    /// The endpoint in `config/fixtures/host/tools.json` (profile tests).
    #[cfg(test)]
    pub(crate) fn fixture() -> Self {
        Self::from_fixture("current")
    }

    #[cfg(test)]
    pub(crate) fn rotated_fixture() -> Self {
        Self::from_fixture("rotated")
    }

    #[cfg(test)]
    fn from_fixture(which: &str) -> Self {
        let f: serde_json::Value =
            serde_json::from_str(include_str!("../../../../config/fixtures/host/tools.json"))
                .expect("tools fixture");
        Self::new(
            f["url"].as_str().expect("fixture url"),
            f["tokens"][which].as_str().expect("fixture token"),
        )
    }
}
