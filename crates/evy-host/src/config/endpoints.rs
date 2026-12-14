//! URL and address rules: validation of the Ollama origin, the container gateway and the explicit
//! container URL, and derivation of every URL a container uses from them.
//!
//! Errors name the variable and the expected shape, never the rejected value (it could hold a
//! credential).

use std::net::{IpAddr, Ipv4Addr};

use anyhow::{Result, bail};
use url::{Host, Url};

use super::defaults::{DOCKER, HOST, MODEL};
use super::{DockerNetwork, Os};
use crate::contracts::{MCP, PREFLIGHT};

/// A host name or address a container uses to reach this machine.
pub type Gateway = Host<String>;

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

/// Packaged gateway for `os`. Host networking uses the loopback address the tool server binds,
/// because the container shares it. Bridge networking uses the name in `config/docker.json`.
pub(crate) fn default_gateway(os: Os) -> String {
    match *DOCKER.network.get(os) {
        DockerNetwork::Host => HOST.loopback.to_string(),
        DockerNetwork::Bridge => DOCKER.gateway.clone(),
    }
}

/// Parse a gateway (packaged default or `EVY_DOCKER_HOSTNAME`): a host name or IP, no port.
///
/// On a bridge network, loopback is the container itself and is refused. `allow_custom`
/// (`EVY_ALLOW_CUSTOM_GATEWAY`) admits names outside the packaged policy; the returned warning
/// says what that trusts. On the host network the container already shares this machine's
/// loopback, so only the address the tool server binds is accepted (another loopback address or
/// `localhost` could reach a different listener) and `allow_custom` changes nothing.
pub fn parse_gateway(
    name: &str,
    value: &str,
    allow_custom: bool,
    os: Os,
) -> Result<(Gateway, Option<String>)> {
    let network = *DOCKER.network.get(os);
    let default_gateway = default_gateway(os);
    let shape = format!("a host name or IP address such as {default_gateway}");
    let bracketed;
    let candidate = if value.contains(':') && !value.starts_with('[') {
        bracketed = format!("[{value}]");
        bracketed.as_str()
    } else {
        value
    };
    if candidate.contains(['/', '@', '?', '#']) || candidate.chars().any(char::is_whitespace) {
        bail!("{name} must be {shape}, without a scheme, port or path");
    }
    let Ok(host) = Host::parse(candidate) else {
        bail!("{name} must be {shape}, without a scheme, port or path");
    };
    let borrowed = borrow(&host);
    if is_unspecified(&borrowed) {
        bail!("{name} must not be a wildcard address ({shape})");
    }
    match network {
        DockerNetwork::Host if host == ip_host(HOST.loopback) => return Ok((host, None)),
        DockerNetwork::Host => bail!(
            "{name} must be {}, the address the tool server listens on, because on this system containers share the machine's network",
            HOST.loopback
        ),
        DockerNetwork::Bridge => reject_bridge_loopback(name, &borrowed, &shape)?,
    }
    if allowed_by_policy(&borrowed, &default_gateway) {
        return Ok((host, None));
    }
    if !allow_custom {
        bail!(
            "{name} is outside the trusted Docker and Podman gateways; set {} to trust it",
            super::environment::name(super::defaults::EnvTarget::AllowCustomGateway)
        );
    }
    let warning = format!(
        "{name} names a custom gateway ({host}): runtimes send it the MCP bearer token over HTTP"
    );
    Ok((host, Some(warning)))
}

fn borrow(host: &Gateway) -> Host<&str> {
    match host {
        Host::Domain(d) => Host::Domain(d.as_str()),
        Host::Ipv4(ip) => Host::Ipv4(*ip),
        Host::Ipv6(ip) => Host::Ipv6(*ip),
    }
}

/// On a bridge network loopback is the container itself.
fn reject_bridge_loopback(name: &str, host: &Host<&str>, shape: &str) -> Result<()> {
    if is_loopback(host) {
        bail!(
            "{name} must not be a loopback address: inside a container that is the container itself ({shape})"
        );
    }
    Ok(())
}

/// The resolved default gateway and its additional aliases, and private addresses when the
/// policy allows them. An override never trusts itself: it must be one of these or opt in.
fn allowed_by_policy(host: &Host<&str>, default_gateway: &str) -> bool {
    let policy = &DOCKER.gateway_policy;
    match host {
        Host::Domain(d) => std::iter::once(default_gateway)
            .chain(policy.additional_aliases.iter().map(String::as_str))
            .any(|a| a.eq_ignore_ascii_case(d)),
        Host::Ipv4(ip) => policy.allow_private_addresses && ip.is_private(),
        Host::Ipv6(ip) => policy.allow_private_addresses && ip.is_unique_local(),
    }
}

/// The OpenAI-compatible base a container uses. On the host network the container shares this
/// machine's network, so it uses the origin itself. On a bridge network a loopback origin is
/// reached through the gateway on the same scheme and port, any other origin as is. The API path
/// is appended once.
pub fn derive_container_base(
    origin: &OllamaOrigin,
    gateway: &Gateway,
    network: DockerNetwork,
    api_path: &str,
) -> Url {
    let mut url = origin.url.clone();
    if network == DockerNetwork::Bridge
        && is_loopback(&url.host().expect("validated origins have a host"))
    {
        set_gateway(&mut url, gateway);
    }
    url.set_path(api_path);
    url
}

/// The packaged container base, for messages: the default origin seen through `default_gateway`.
fn example_container_base(api_path: &str, default_gateway: &str) -> String {
    let mut url = Url::parse(&MODEL.ollama_url).expect("the packaged origin parses");
    let _ = url.set_host(Some(default_gateway));
    format!("{}{api_path}", url.as_str().trim_end_matches('/'))
}

/// Parse `EVY_DOCKER_OLLAMA_URL`: a complete base ending in the API path. On the host network the
/// container shares this machine's network, so it reaches exactly what EVY reaches: the URL must
/// have the scheme, host and port of `origin`, the Ollama EVY probes, and no gateway is trusted.
/// On a bridge network loopback is the container itself, and plain http to a host other than
/// loopback is accepted only towards a gateway the policy trusts.
pub fn parse_container_base(
    name: &str,
    value: &str,
    api_path: &str,
    allow_custom: bool,
    os: Os,
    origin: &OllamaOrigin,
) -> Result<Url> {
    let network = *DOCKER.network.get(os);
    let default_gateway = default_gateway(os);
    let shape = format!(
        "a base URL such as {}",
        example_container_base(api_path, &default_gateway)
    );
    let mut url = parse_http(name, value, &shape)?;
    if url.path().trim_end_matches('/') != api_path {
        bail!("{name} must end in {api_path} ({shape})");
    }
    url.set_path(api_path);
    normalise_localhost(&mut url);
    if network == DockerNetwork::Host {
        let same_origin = url.scheme() == origin.url.scheme()
            && url.host() == origin.url.host()
            && url.port_or_known_default() == origin.url.port_or_known_default();
        if !same_origin {
            bail!(
                "{name} must use the same scheme, host and port as {}, because on this system containers share the machine's network ({shape})",
                super::environment::name(super::defaults::EnvTarget::OllamaUrl)
            );
        }
        return Ok(url);
    }
    let host = url.host().expect("checked");
    reject_bridge_loopback(name, &host, &shape)?;
    if url.scheme() == "http" && !allowed_by_policy(&host, &default_gateway) && !allow_custom {
        bail!("{name} must use https, or http towards a trusted Docker gateway ({shape})");
    }
    Ok(url)
}

fn set_gateway(url: &mut Url, gateway: &Gateway) {
    match gateway {
        Host::Domain(d) => url.set_host(Some(d)).expect("validated gateway name"),
        Host::Ipv4(ip) => url
            .set_ip_host(IpAddr::V4(*ip))
            .expect("http URLs accept an IP host"),
        Host::Ipv6(ip) => url
            .set_ip_host(IpAddr::V6(*ip))
            .expect("http URLs accept an IP host"),
    }
}

/// The MCP endpoint on `host` at `port`, built from the route contract shared with the router.
pub fn mcp_url(host: &Gateway, port: u16) -> Url {
    route_url(&MCP.scheme, host, port, &MCP.route)
}

/// The MCP endpoint at a bound socket address (the local caller's view).
pub fn mcp_local_url(addr: std::net::SocketAddr) -> Url {
    mcp_url(&ip_host(addr.ip()), addr.port())
}

/// The private permission endpoint on `host` at `port`: the same listener as MCP, on the route
/// of the preflight contract.
pub fn permission_url(host: &Gateway, port: u16) -> Url {
    route_url(&PREFLIGHT.scheme, host, port, &PREFLIGHT.route)
}

/// The private permission endpoint at a bound socket address (the local caller's view).
pub fn permission_local_url(addr: std::net::SocketAddr) -> Url {
    permission_url(&ip_host(addr.ip()), addr.port())
}

fn route_url(scheme: &str, host: &Gateway, port: u16, route: &str) -> Url {
    let mut url = Url::parse(&format!("{scheme}://{host}"))
        .expect("a contract scheme and a validated host form a URL");
    url.set_port(Some(port)).expect("http URLs take a port");
    url.set_path(route);
    url
}

fn ip_host(ip: IpAddr) -> Gateway {
    match ip {
        IpAddr::V4(ip) => Host::Ipv4(ip),
        IpAddr::V6(ip) => Host::Ipv6(ip),
    }
}
