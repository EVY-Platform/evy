//! The step that installs the newest long-term release of a program whose makers publish an index of
//! releases, an archive for each platform and the archives' SHA-256 sums: Node.js.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, ensure};
use evy_contracts::{fill, version};
use serde::Deserialize;
use serde_json::Value;

use crate::config::InstallSettings;
use crate::deps::command;
use crate::deps::download::{self, Transport};
use crate::disk::{blocking, path_text, remove_path};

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
    /// The folder the release is in then. One that is there already is used when `program` in it is
    /// the tool, and otherwise left alone.
    to: String,
    program: String,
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

    /// The newest release and its places. Installs nothing.
    pub(super) async fn newest(&self, site: &Site<'_>) -> Result<Newest> {
        let index = self.fetch_text(site, &self.index, "index").await?;
        let version = newest_long_term(&index)?;
        let named = [
            ("version", version.as_str()),
            ("platform", self.platform()?),
        ];
        let filled = |template: &str| (site.fill)(&fill(template, &named));
        let to = PathBuf::from(filled(&self.to)?);
        Ok(Newest {
            program: to.join(&self.program),
            to,
            link: filled(&self.link)?.into(),
            archive: filled(&self.archive)?,
            sums: filled(&self.sums)?,
            version,
        })
    }

    /// Downloads the release, checks it and puts it in its place.
    pub(super) async fn install(&self, site: &Site<'_>, newest: &Newest) -> Result<()> {
        let url = &newest.archive;
        let (_, name) = url.rsplit_once('/').context("the archive has no name")?;
        let sums = self.fetch_text(site, &newest.sums, "sums").await?;
        let published = published_sum(&sums, name)?;
        let archive = site.work.join(name);
        let actual = self.fetch(site, name, url, &archive).await?;
        ensure!(
            actual.eq_ignore_ascii_case(published),
            "the download of {name} does not match the SHA-256 published beside it (expected \
             {published}, got {actual})"
        );

        let unpacked = beside(&newest.to);
        std::fs::create_dir_all(&unpacked)
            .with_context(|| format!("creating {}", unpacked.display()))?;
        let values = [
            ("archive", path_text(&archive)?),
            ("folder", path_text(&unpacked)?),
        ];
        let argv: Vec<String> = (self.unpack.iter())
            .map(|word| fill(word, &values))
            .collect();
        if let Err(error) = command::run(site.settings, &argv, site.work, site.env).await {
            blocking("clearing the release's folder", move || {
                remove_path(&unpacked)
            })
            .await
            .context(error.to_string())?;
            return Err(error);
        }
        publish(&unpacked, &newest.to, &newest.link)
    }

    async fn fetch(&self, site: &Site<'_>, name: &str, url: &str, to: &Path) -> Result<String> {
        let limit = Some(self.max_bytes);
        download::fetch(site.transport, site.settings, name, url, to, limit).await
    }

    async fn fetch_text(&self, site: &Site<'_>, url: &str, name: &str) -> Result<String> {
        let to = site.work.join(name);
        self.fetch(site, site.tool, url, &to).await?;
        let text = tokio::fs::read_to_string(&to).await;
        text.with_context(|| format!("reading what {url} gave"))
    }
}

/// Where and with what the step runs.
pub(super) struct Site<'a> {
    pub(super) tool: &'a str,
    pub(super) transport: Transport,
    pub(super) settings: &'a InstallSettings,
    /// The folder of the running install.
    pub(super) work: &'a Path,
    pub(super) env: &'a [(OsString, OsString)],
    /// Puts the values of the tool's place into a string of the spec.
    pub(super) fill: &'a (dyn Fn(&str) -> Result<String> + Send + Sync),
}

/// The newest long-term release and where it belongs.
pub(super) struct Newest {
    pub(super) version: String,
    /// The tool, when the release is there already.
    pub(super) program: PathBuf,
    to: PathBuf,
    link: PathBuf,
    archive: String,
    sums: String,
}

impl Newest {
    /// Uses the release that is there.
    pub(super) fn link(&self) -> Result<()> {
        point(&self.link, &self.to)
    }
}

/// The version of the newest release that has a long-term line. The index is in no promised order.
fn newest_long_term(index: &str) -> Result<String> {
    let releases: Vec<Release> = serde_json::from_str(index).context("reading the releases")?;
    let mut newest = Vec::new();
    for release in releases.iter().filter(|release| release.lts.is_string()) {
        let version = &release.version;
        newest = newest.max(version::parts(version.trim_start_matches('v'))?);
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

/// Where `path` is prepared: in the same folder, so that one rename puts it in its place, and under a
/// name nothing else has.
fn beside(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{}", uuid::Uuid::new_v4().simple()));
    PathBuf::from(name)
}

/// Moves the `unpacked` release to `to` and points `link` at it. A folder that is there already may be
/// the owner's: the release then keeps its own.
fn publish(unpacked: &Path, to: &Path, link: &Path) -> Result<()> {
    if to.symlink_metadata().is_ok() {
        return point(link, unpacked);
    }
    std::fs::rename(unpacked, to).with_context(|| format!("moving it to {}", to.display()))?;
    point(link, to)
}

/// Until the rename the link leads to the release that was in use before.
fn point(link: &Path, to: &Path) -> Result<()> {
    let new_link = beside(link);
    std::os::unix::fs::symlink(to, &new_link)
        .and_then(|()| std::fs::rename(&new_link, link))
        .with_context(|| format!("linking {}", link.display()))
}
