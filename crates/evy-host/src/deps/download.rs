//! What a tool's makers serve: a download to a file, a short text, or where an address leads. Each is
//! bounded in time and size.

use std::fmt;
use std::path::Path;

use anyhow::{Context as _, Result, ensure};
use data_encoding::HEXLOWER;
use reqwest::header::LOCATION;
use reqwest::redirect::Policy;
use reqwest::{Client, Response};
use sha2::{Digest as _, Sha256};
use tokio::io::AsyncWriteExt as _;

use crate::config::InstallSettings;

/// What a download may come over. Only a test has another choice, since its site is on this computer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Transport {
    #[default]
    Https,
    #[cfg(test)]
    Plain,
}

/// A download that did not get through, in its own words.
#[derive(Debug)]
pub(super) struct Unreached(String);

impl fmt::Display for Unreached {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unreached {}

/// Returns the SHA-256 of what arrived. `transport` counts for the address and every redirect.
pub(super) async fn fetch(
    transport: Transport,
    settings: &InstallSettings,
    name: &str,
    url: &str,
    file: &Path,
    max_bytes: Option<u64>,
) -> Result<String> {
    let fetch = fetch_large(transport, settings, name, url, file, max_bytes, &|_| ());
    in_time(settings, name, fetch).await
}

/// [`fetch`] of what a slow line takes long for: it is not bounded in time while something arrives, and
/// `told` hears each new percent of it.
pub(super) async fn fetch_large(
    transport: Transport,
    settings: &InstallSettings,
    name: &str,
    url: &str,
    file: &Path,
    max_bytes: Option<u64>,
    told: &(dyn Fn(u64) + Send + Sync),
) -> Result<String> {
    if let Some(parent) = file.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let client = client(transport, settings, Policy::default())?;
    let mut body = Body::of(&client, name, url, max_bytes).await?;
    let all = body.response.content_length().filter(|all| *all > 0);
    let mut out = tokio::fs::File::create(file)
        .await
        .with_context(|| format!("creating {}", file.display()))?;
    let mut hasher = Sha256::new();
    let (mut got, mut last) = (0, 0);
    while let Some(chunk) = body.next().await? {
        hasher.update(&chunk);
        out.write_all(&chunk)
            .await
            .with_context(|| format!("writing {}", file.display()))?;
        got += u64::try_from(chunk.len())?;
        let percent = all.map_or(0, |all| got * 100 / all);
        if percent > last {
            last = percent;
            told(percent);
        }
    }
    out.flush().await?;
    Ok(HEXLOWER.encode(&hasher.finalize()))
}

/// The text at `url`, kept in no file.
pub(super) async fn text(
    transport: Transport,
    settings: &InstallSettings,
    name: &str,
    url: &str,
    max_bytes: u64,
) -> Result<String> {
    let client = client(transport, settings, Policy::default())?;
    let text = async {
        let mut body = Body::of(&client, name, url, Some(max_bytes)).await?;
        let mut text = Vec::new();
        while let Some(chunk) = body.next().await? {
            text.extend_from_slice(&chunk);
        }
        String::from_utf8(text).with_context(|| format!("reading what {url} gave"))
    };
    in_time(settings, name, text).await
}

/// Where `url` leads, which is not asked itself.
pub(super) async fn redirect(
    transport: Transport,
    settings: &InstallSettings,
    name: &str,
    url: &str,
) -> Result<String> {
    let client = client(transport, settings, Policy::none())?;
    let to = async {
        let answer = ask(&client, name, url).await?;
        let to = answer.headers().get(LOCATION);
        let to = to.with_context(|| format!("{url} leads nowhere"))?;
        ensure!(answer.status().is_redirection(), "{url} leads nowhere");
        Ok(to.to_str().context("reading where it leads")?.to_owned())
    };
    in_time(settings, name, to).await
}

fn client(transport: Transport, settings: &InstallSettings, redirects: Policy) -> Result<Client> {
    Client::builder()
        .https_only(transport == Transport::Https)
        .redirect(redirects)
        .connect_timeout(settings.connect_timeout)
        .read_timeout(settings.read_timeout)
        .build()
        .context("building the download client")
}

async fn ask(client: &Client, name: &str, url: &str) -> Result<Response> {
    (client.get(url).send().await)
        .and_then(Response::error_for_status)
        .with_context(|| Unreached(format!("downloading {name} from {url}")))
}

async fn in_time<T>(
    settings: &InstallSettings,
    name: &str,
    download: impl Future<Output = Result<T>>,
) -> Result<T> {
    let limit = settings.step_timeout;
    let ended = tokio::time::timeout(limit, download).await;
    ended.map_err(|_elapsed| Unreached(format!("downloading {name} took longer than {limit:?}")))?
}

/// An answer that is read until it is larger than allowed.
struct Body<'a> {
    name: &'a str,
    url: &'a str,
    response: Response,
    left: Option<u64>,
}

impl<'a> Body<'a> {
    async fn of(
        client: &Client,
        name: &'a str,
        url: &'a str,
        max_bytes: Option<u64>,
    ) -> Result<Body<'a>> {
        Ok(Body {
            name,
            url,
            response: ask(client, name, url).await?,
            left: max_bytes,
        })
    }

    async fn next(&mut self) -> Result<Option<Vec<u8>>> {
        let Body { name, url, .. } = self;
        let chunk = self.response.chunk().await;
        let Some(chunk) =
            chunk.with_context(|| Unreached(format!("downloading {name} from {url}")))?
        else {
            return Ok(None);
        };
        if let Some(left) = &mut self.left {
            *left = left
                .checked_sub(u64::try_from(chunk.len())?)
                .with_context(|| format!("the download of {name} is larger than allowed"))?;
        }
        Ok(Some(chunk.to_vec()))
    }
}
