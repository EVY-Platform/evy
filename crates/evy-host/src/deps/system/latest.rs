//! The step that installs the newest long-term release of a program whose makers publish an index of
//! releases, an archive for each platform and the archives' SHA-256 sums: Node.js.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, ensure};
use evy_contracts::fill;
use serde::Deserialize;
use serde_json::Value;

use crate::config::InstallSettings;
use crate::deps::recipe::remove_path;
use crate::deps::{command, download};
use crate::disk::{blocking, path_text};
use crate::text::version_parts;

/// Its strings may also name `{version}`, the release's, and `{platform}`, this computer's.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Latest {
    /// A JSON list of [`Release`].
    index: String,
    archive: String,
    /// The sums of a release's files, as `sha256sum` prints them.
    sums: String,
    /// By processor: how the archives name this system on it.
    platforms: BTreeMap<String, String>,
    /// The most that any of the three downloads may hold.
    max_bytes: u64,
    /// Unpacks `{archive}` into the folder `{folder}`.
    unpack: Vec<String>,
    /// The folder the release is in then.
    to: String,
    /// The link to the folder of the release in use.
    link: String,
}

#[derive(Debug, Deserialize)]
struct Release {
    version: String,
    /// The name of its long-term line, or `false`.
    lts: Value,
}

impl Latest {
    pub(super) fn validate(&self) -> Result<()> {
        self.platform()?;
        ensure!(!self.unpack.is_empty(), "nothing unpacks {}", self.archive);
        Ok(())
    }

    pub(super) fn sources(&self) -> [&str; 3] {
        [&self.index, &self.archive, &self.sums]
    }

    fn platform(&self) -> Result<&str> {
        let processor = std::env::consts::ARCH;
        let platform = self.platforms.get(processor).map(String::as_str);
        platform.with_context(|| format!("{} has no {processor} archive", self.archive))
    }

    /// Runs the step for `tool`, with its downloads in `work`. `fill_in` fills the values every spec
    /// may name.
    pub(super) async fn install(
        &self,
        tool: &str,
        settings: &InstallSettings,
        work: &Path,
        env: &[(OsString, OsString)],
        fill_in: impl Fn(&str) -> Result<String> + Send + Sync,
    ) -> Result<()> {
        let index = work.join("index");
        let index = (self.fetch_text(tool, settings, &self.index, &index)).await?;
        let version = newest_long_term(&index)?;
        let named = [
            ("version", version.as_str()),
            ("platform", self.platform()?),
        ];
        let filled = |template: &str| fill_in(&fill(template, &named));

        let url = filled(&self.archive)?;
        let (_, name) = url.rsplit_once('/').context("the archive has no name")?;
        let sums = filled(&self.sums)?;
        let sums = (self.fetch_text(tool, settings, &sums, &work.join("sums"))).await?;
        let published = published_sum(&sums, name)?;
        let archive = work.join(name);
        let actual = download::fetch(settings, name, &url, &archive, Some(self.max_bytes)).await?;
        ensure!(
            actual.eq_ignore_ascii_case(published),
            "the download of {name} does not match the SHA-256 published beside it (expected \
             {published}, got {actual})"
        );

        let to = PathBuf::from(filled(&self.to)?);
        let partial = beside(&to);
        let folder = partial.clone();
        blocking("preparing the release's folder", move || {
            remove_path(&folder)?;
            std::fs::create_dir_all(&folder)
                .with_context(|| format!("creating {}", folder.display()))
        })
        .await?;
        let values = [
            ("archive", path_text(&archive)?),
            ("folder", path_text(&partial)?),
        ];
        let argv: Vec<String> = (self.unpack.iter())
            .map(|word| fill(word, &values))
            .collect();
        command::run(settings, &argv, work, env).await?;
        let link = PathBuf::from(filled(&self.link)?);
        blocking("putting the release in its place", move || {
            publish(&partial, &to, &link)
        })
        .await
    }

    async fn fetch_text(
        &self,
        tool: &str,
        settings: &InstallSettings,
        url: &str,
        to: &Path,
    ) -> Result<String> {
        download::fetch(settings, tool, url, to, Some(self.max_bytes)).await?;
        let text = tokio::fs::read_to_string(to).await;
        text.with_context(|| format!("reading what {url} gave"))
    }
}

/// The version of the newest release that has a long-term line. The index is in no promised order.
fn newest_long_term(index: &str) -> Result<String> {
    let releases: Vec<Release> = serde_json::from_str(index).context("reading the releases")?;
    let mut newest = Vec::new();
    for release in releases.iter().filter(|release| release.lts.is_string()) {
        let version = &release.version;
        newest = newest.max(version_parts(version.trim_start_matches('v'))?);
    }
    ensure!(!newest.is_empty(), "the index lists no long-term release");
    // Written again from its numbers, since it becomes part of paths.
    let parts: Vec<String> = newest.iter().map(u64::to_string).collect();
    Ok(parts.join("."))
}

fn published_sum<'a>(sums: &'a str, name: &str) -> Result<&'a str> {
    (sums.lines())
        .filter_map(|line| line.split_once(char::is_whitespace))
        .find_map(|(sum, file)| (file.trim_start() == name).then_some(sum))
        .with_context(|| format!("no SHA-256 is published for {name}"))
}

/// Where `path` is prepared: in the same folder, so that one rename puts it in its place.
fn beside(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".partial");
    PathBuf::from(name)
}

/// Moves the unpacked release to `to` and points `link` at it. Until the last rename the link leads
/// to the release that was in use before.
fn publish(partial: &Path, to: &Path, link: &Path) -> Result<()> {
    remove_path(to)?;
    std::fs::rename(partial, to).with_context(|| format!("moving it to {}", to.display()))?;
    let new_link = beside(link);
    remove_path(&new_link)?;
    std::os::unix::fs::symlink(to, &new_link)
        .and_then(|()| std::fs::rename(&new_link, link))
        .with_context(|| format!("linking {}", link.display()))
}
