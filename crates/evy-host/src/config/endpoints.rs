//! URL and address rules: validation of the Ollama origin, and the URLs the runtimes use to reach
//! the model and EVY's tool server on this machine.
//!
//! Errors name the variable and the expected shape, never the rejected value (it could hold a
//! credential).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use anyhow::{Result, bail};
use url::{Host, Url};

use super::defaults::MODEL;
use crate::contracts::{MCP, PREFLIGHT};

/// How an Ollama origin is treated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OllamaManagement {
    /// Loopback over http: EVY may start `ollama serve` and pull a missing model.
    Local,
    /// Anything else: probed only. EVY never starts, pulls into or reconfigures it.
    External,
}

/// The Ollama origin EVY's own requests use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OllamaOrigin {
    url: Url,
    management: OllamaManagement,
}

impl OllamaOrigin {
    pub fn url(&self) -> &Url {
        &self.url
    }

    pub fn management(&self) -> OllamaManagement {
        self.management
    }

    /// The same URL treated as externally managed (lets a test serve plain http on loopback
    /// while exercising the external path).
    #[doc(hidden)]
    pub fn external_for_tests(url: Url) -> Self {
        OllamaOrigin {
            url,
            management: OllamaManagement::External,
        }
    }

    /// `scheme://host:port` without a trailing slash, for joining API paths.
    pub fn base(&self) -> String {
        self.url.as_str().trim_end_matches('/').to_owned()
    }

    /// `host:port` as `OLLAMA_HOST` takes it (IPv6 in brackets). Only for a local origin.
    pub fn host_port(&self) -> Option<String> {
        if self.management != OllamaManagement::Local {
            return None;
        }
        let port = self.url.port_or_known_default()?;
        Some(format!("{}:{port}", self.url.host()?))
    }
}

/// Is this host this machine's loopback? `localhost` counts (and is normalised to 127.0.0.1).
fn is_loopback(host: &Host<&str>) -> bool {
    match host {
        Host::Domain(d) => d.eq_ignore_ascii_case("localhost"),
        Host::Ipv4(ip) => ip.is_loopback(),
        Host::Ipv6(ip) => ip.is_loopback(),
    }
}

fn is_unspecified(host: &Host<&str>) -> bool {
    match host {
        Host::Domain(_) => false,
        Host::Ipv4(ip) => ip.is_unspecified(),
        Host::Ipv6(ip) => ip.is_unspecified(),
    }
}

/// Shared checks for an http(s) URL from an override.
fn parse_http(name: &str, value: &str, shape: &str) -> Result<Url> {
    let Ok(url) = Url::parse(value) else {
        bail!("{name} must be {shape}");
    };
    if !matches!(url.scheme(), "http" | "https") {
        bail!("{name} must use http or https ({shape})");
    }
    if !url.username().is_empty() || url.password().is_some() {
        bail!("{name} must not contain credentials ({shape})");
    }
    if url.query().is_some() || url.fragment().is_some() {
        bail!("{name} must not have a query or fragment ({shape})");
    }
    let Some(host) = url.host() else {
        bail!("{name} must name a host ({shape})");
    };
    if is_unspecified(&host) {
        bail!("{name} must name a reachable host, not a wildcard address ({shape})");
    }
    if url.port() == Some(0) {
        bail!("{name} must not use port 0 ({shape})");
    }
    Ok(url)
}

/// `localhost` becomes 127.0.0.1, so URLs naming this machine compare equal however they spell it.
fn normalise_localhost(url: &mut Url) {
    if url
        .host_str()
        .is_some_and(|h| h.eq_ignore_ascii_case("localhost"))
    {
        url.set_ip_host(IpAddr::V4(Ipv4Addr::LOCALHOST))
            .expect("http URLs accept an IP host");
    }
}

/// Parse the host Ollama origin (packaged default or `EVY_OLLAMA_URL`).
pub fn parse_ollama_origin(name: &str, value: &str) -> Result<OllamaOrigin> {
    let shape = format!("an origin such as {}", MODEL.ollama_url);
    let mut url = parse_http(name, value, &shape)?;
    if url.path() != "/" {
        bail!("{name} must be an origin without a path ({shape})");
    }
    let local = is_loopback(&url.host().expect("checked"));
    normalise_localhost(&mut url);
    let management = match (local, url.scheme()) {
        (true, "http") => OllamaManagement::Local,
        (true, _) => OllamaManagement::External,
        (false, "https") => OllamaManagement::External,
        (false, _) => bail!("{name} must use https for a host other than this machine ({shape})"),
    };
    Ok(OllamaOrigin { url, management })
}

/// The OpenAI-compatible base a runtime uses: the origin EVY probes, with the API path. Runtimes
/// run on this machine, so they reach exactly what EVY reaches.
pub fn runtime_base(origin: &OllamaOrigin, api_path: &str) -> Url {
    let mut url = origin.url.clone();
    url.set_path(api_path);
    url
}

/// The MCP endpoint at the tool server's bound loopback address, built from the route contract
/// shared with the router.
pub fn mcp_url(addr: SocketAddr) -> Url {
    route_url(&MCP.scheme, addr, &MCP.route)
}

/// The private permission endpoint: the same listener as MCP, on the route of the preflight
/// contract.
pub fn permission_url(addr: SocketAddr) -> Url {
    route_url(&PREFLIGHT.scheme, addr, &PREFLIGHT.route)
}

fn route_url(scheme: &str, addr: SocketAddr, route: &str) -> Url {
    let host = match addr.ip() {
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => format!("[{ip}]"),
    };
    let mut url = Url::parse(&format!("{scheme}://{host}"))
        .expect("a contract scheme and an IP address form a URL");
    url.set_port(Some(addr.port()))
        .expect("http URLs take a port");
    url.set_path(route);
    url
}
