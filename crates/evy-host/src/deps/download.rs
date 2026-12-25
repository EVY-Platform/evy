//! A download to a file, bounded in time and size.

use std::path::Path;

use anyhow::{Context as _, Result, anyhow};
use data_encoding::HEXLOWER;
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

/// Returns the SHA-256 of what arrived. `transport` counts for the address and every redirect.
pub(super) async fn fetch(
    transport: Transport,
    settings: &InstallSettings,
    name: &str,
    url: &str,
    file: &Path,
    max_bytes: Option<u64>,
) -> Result<String> {
    if let Some(parent) = file.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let client = reqwest::Client::builder()
        .https_only(transport == Transport::Https)
        .connect_timeout(settings.connect_timeout)
        .read_timeout(settings.read_timeout)
        .build()
        .context("building the download client")?;
    let fetch = async {
        let mut response = client
            .get(url)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .with_context(|| format!("downloading {name} from {url}"))?;
        let mut out = tokio::fs::File::create(file)
            .await
            .with_context(|| format!("creating {}", file.display()))?;
        let mut hasher = Sha256::new();
        let mut left = max_bytes;
        while let Some(chunk) = response
            .chunk()
            .await
            .with_context(|| format!("downloading {name} from {url}"))?
        {
            if let Some(left) = &mut left {
                *left = left
                    .checked_sub(u64::try_from(chunk.len())?)
                    .with_context(|| format!("the download of {name} is larger than allowed"))?;
            }
            hasher.update(&chunk);
            out.write_all(&chunk)
                .await
                .with_context(|| format!("writing {}", file.display()))?;
        }
        out.flush().await?;
        anyhow::Ok(HEXLOWER.encode(&hasher.finalize()))
    };
    tokio::time::timeout(settings.step_timeout, fetch)
        .await
        .map_err(|_elapsed| {
            anyhow!(
                "downloading {name} took longer than {:?}",
                settings.step_timeout
            )
        })?
}
