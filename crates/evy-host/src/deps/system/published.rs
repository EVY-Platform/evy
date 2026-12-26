//! Where the makers of a tool say which version is their latest: `newest` in its spec.

use anyhow::{Context as _, Result, ensure};
use evy_contracts::version;
use serde::Deserialize;
use serde_json::Value;

use super::latest::Latest;
use crate::config::InstallSettings;
use crate::deps::download::{self, Transport};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Published {
    /// The JSON at `url` has it at `pointer`.
    Json {
        url: String,
        pointer: String,
        max_bytes: u64,
    },
    /// `url` leads to the page of the latest release, whose address is `prefix` and the version.
    Redirect { url: String, prefix: String },
    /// The release index of the tool's own `latest` step.
    Index,
    /// EVY can use only this version, so there is never a newer one.
    Pinned { version: String },
}

/// Whom to ask, and how.
pub(super) struct Asking<'a> {
    pub(super) tool: &'a str,
    pub(super) transport: Transport,
    pub(super) settings: &'a InstallSettings,
    /// The tool's `latest` step on this system, if it has one.
    pub(super) index: Option<&'a Latest>,
}

impl Published {
    /// The addresses it names.
    pub(super) fn sources(&self) -> Vec<&str> {
        match self {
            Published::Json { url, .. } => vec![url],
            Published::Redirect { url, prefix } => vec![url, prefix],
            Published::Index | Published::Pinned { .. } => Vec::new(),
        }
    }

    /// The only version that EVY can use, if there is one.
    pub(super) fn pinned(&self) -> Option<&str> {
        match self {
            Published::Pinned { version } => Some(version),
            Published::Json { .. } | Published::Redirect { .. } | Published::Index => None,
        }
    }

    pub(super) async fn version(&self, asking: &Asking<'_>) -> Result<String> {
        let Asking {
            tool,
            transport,
            settings,
            index,
        } = *asking;
        let version = match self {
            Published::Json {
                url,
                pointer,
                max_bytes,
            } => {
                let text = download::text(transport, settings, tool, url, *max_bytes).await?;
                let answer: Value = serde_json::from_str(&text)
                    .with_context(|| format!("reading what {url} gave"))?;
                let version = answer.pointer(pointer).and_then(Value::as_str);
                let version = version.with_context(|| format!("{url} gave no {pointer}"))?;
                version.to_owned()
            }
            Published::Redirect { url, prefix } => {
                let to = download::redirect(transport, settings, tool, url).await?;
                let version = to.strip_prefix(prefix.as_str());
                let version = version.with_context(|| format!("{url} leads to {to}"))?;
                version.to_owned()
            }
            Published::Index => {
                let latest = index.context("the tool has no release index")?;
                latest.version(transport, settings, tool).await?
            }
            Published::Pinned { version } => version.clone(),
        };
        ensure_version(&version)?;
        Ok(version)
    }
}

/// That `text` is a version: dotted numbers, and at most a suffix of letters, digits, dots and dashes.
pub(super) fn ensure_version(text: &str) -> Result<()> {
    // One number alone may be anything.
    let dotted = version::parts(text).is_ok_and(|parts| parts.len() > 1);
    let plain = |c: char| c.is_ascii_alphanumeric() || ".-+".contains(c);
    ensure!(
        dotted && text.chars().all(plain),
        "{text:?} is not a version"
    );
    Ok(())
}
