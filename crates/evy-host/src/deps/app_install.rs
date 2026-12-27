//! Installs an application the owner lacks from its maker's disk image, for the owner alone and
//! without administrator rights: `app_install` in `config/runtimes/browser.json`.
//!
//! - The image has no pinned hash, because its maker replaces it with every release: the app's
//!   signature is what is checked, in the image and again on the copy.
//! - The lock is held until the folders are gone, by an install that was dropped too.
//! - What a killed install left (an attached image keeps its folder) is cleared before the
//!   next install.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result, bail, ensure};
use async_trait::async_trait;
use evy_contracts::{FILES, fill};
use rustix::fs::{CWD, RenameFlags, renameat_with};
use rustix::io::Errno;
use serde::Deserialize;

use super::command;
use super::download::{self, Transport};
use super::environment::HostEnvironment;
use crate::config::InstallSettings;
use crate::deps::progress::ProgressSink;
use crate::digest::sha256_hex;
use crate::disk::{blocking, lock, path_text, remove_path};
use crate::process_group::{Killing, Signalled, end_group_now};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AppRecipe {
    url: String,
    app: String,
    pub destination: String,
    /// What the app's code signature must satisfy, in the code signing requirement language.
    requirement: String,
    files: Files,
    commands: Commands,
    progress: Progress,
    /// Why an install stops at a link: `{destination}` is where it points from.
    linked: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Files {
    /// In the installer's folder: held while an install runs or is cleared.
    lock: String,
    /// In the installer's folder; the next two are inside it.
    work: String,
    image: String,
    mount: String,
    /// Beside the destination; `{id}` tells one data folder's from another's.
    staging: String,
    /// Characters of `{id}`.
    id_chars: usize,
}

/// Command lines. `{image}`, `{mount}`, `{app}` (in the image), `{staged}` (its copy) and
/// `{requirement}` are filled in.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Commands {
    attach: Vec<String>,
    check_image: Vec<String>,
    copy: Vec<String>,
    check_copy: Vec<String>,
    detach: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Progress {
    download: String,
    /// `{percent}` of it is there.
    download_part: String,
    check: String,
    copy: String,
}

impl AppRecipe {
    pub(crate) fn validate(&self) -> Result<()> {
        let url = url::Url::parse(&self.url).context("the app's address")?;
        ensure!(url.scheme() == "https", "the app's address must be https");
        let c = &self.commands;
        for command in [&c.attach, &c.check_image, &c.copy, &c.check_copy, &c.detach] {
            ensure!(
                command
                    .first()
                    .is_some_and(|program| Path::new(program).is_absolute()),
                "{command:?} must name its program by its full path"
            );
        }
        for (check, what) in [(&c.check_image, "{app}"), (&c.check_copy, "{staged}")] {
            ensure!(
                check.iter().any(|a| a.contains("{requirement}"))
                    && check.iter().any(|a| a.contains(what)),
                "{check:?} must check {what} against the requirement"
            );
        }
        Ok(())
    }
}

type Told<'a> = dyn Fn(u64) + Send + Sync + 'a;

#[async_trait]
pub(crate) trait Machine: Clone + Send + Sync + 'static {
    /// `told` hears each new percent of it.
    async fn download(&self, name: &str, url: &str, file: &Path, told: &Told<'_>) -> Result<()>;
    async fn run(&self, argv: &[String]) -> Result<()>;
    /// Runs `argv` to its end on this thread (an install that is dropped cannot wait otherwise).
    fn run_now(&self, argv: &[String]) -> Result<()>;
}

/// Installs applications on this computer, for the owner alone.
#[derive(Clone, Debug)]
pub(crate) struct AppInstaller {
    /// Holds the lock, and the downloads while an install runs.
    folder: PathBuf,
    settings: InstallSettings,
    host: HostEnvironment,
    transport: Transport,
}

#[async_trait]
impl Machine for AppInstaller {
    async fn download(&self, name: &str, url: &str, file: &Path, told: &Told<'_>) -> Result<()> {
        let (settings, limit) = (&self.settings, Some(self.settings.max_app_bytes));
        download::fetch_large(self.transport, settings, name, url, file, limit, told).await?;
        Ok(())
    }

    async fn run(&self, argv: &[String]) -> Result<()> {
        let env = self.host.child(&[], &[], &[])?;
        command::run(&self.settings, argv, &self.folder, &env).await
    }

    fn run_now(&self, argv: &[String]) -> Result<()> {
        let (program, args) = argv.split_first().context("an empty command")?;
        let mut command = std::process::Command::new(program);
        command
            .args(args)
            .env_clear()
            .envs(self.host.child(&[], &[], &[])?)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let mut child = (command.spawn()).with_context(|| format!("starting {program}"))?;
        let group = child.id();
        let (ended, end) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "past the limit nobody waits, and the group is killed"
            )]
            let _ = ended.send(child.wait());
        });
        let limit = self.settings.cleanup_timeout;
        let Ok(status) = end.recv_timeout(limit) else {
            let mut killing = Killing::of(group);
            let left = end_group_now(|| killing.look(), limit, self.settings.cleanup_poll);
            let left = match left {
                Signalled::Gone => "",
                Signalled::Sent => ", and still runs",
                Signalled::Refused => ", and is not EVY's to end",
            };
            bail!("{} took longer than {limit:?}{left}", argv.join(" "));
        };
        let status = status.with_context(|| format!("running {program}"))?;
        ensure!(status.success(), "{} failed ({status})", argv.join(" "));
        Ok(())
    }
}

struct Workspace<M: Machine> {
    machine: M,
    recipe: &'static AppRecipe,
    work: PathBuf,
    image: PathBuf,
    mount: PathBuf,
    app: PathBuf,
    staging: PathBuf,
    staged: PathBuf,
    _lock: std::fs::File,
}

impl<M: Machine> Workspace<M> {
    async fn open(
        machine: &M,
        folder: &Path,
        recipe: &'static AppRecipe,
        destination: &Path,
    ) -> Result<Self> {
        let work = folder.join(&recipe.files.work);
        let mount = work.join(&recipe.files.mount);
        let mut id = sha256_hex(path_text(folder)?.as_bytes());
        id.truncate(recipe.files.id_chars);
        let staging = (destination.parent().context("no destination")?)
            .join(fill(&recipe.files.staging, &[("id", &id)]));
        Ok(Workspace {
            machine: machine.clone(),
            recipe,
            image: work.join(&recipe.files.image),
            app: mount.join(&recipe.app),
            staged: staging.join(&recipe.app),
            work,
            mount,
            staging,
            _lock: lock(&folder.join(&recipe.files.lock)).await?,
        })
    }

    fn line(&self, command: &[String]) -> Result<Vec<String>> {
        let values = [
            ("image", path_text(&self.image)?),
            ("mount", path_text(&self.mount)?),
            ("app", path_text(&self.app)?),
            ("staged", path_text(&self.staged)?),
            ("requirement", self.recipe.requirement.as_str()),
        ];
        Ok(command.iter().map(|a| fill(a, &values)).collect())
    }

    fn create(&self) -> Result<()> {
        use std::os::unix::fs::DirBuilderExt as _;
        let beside = self.staging.parent().context("no destination")?;
        std::fs::create_dir_all(beside)
            .with_context(|| format!("creating {}", beside.display()))?;
        for folder in [&self.work, &self.mount, &self.staging] {
            std::fs::DirBuilder::new()
                .mode(FILES.private_dir_mode)
                .create(folder)
                .with_context(|| format!("creating {}", folder.display()))?;
        }
        Ok(())
    }

    /// Fails when something is left: an image that is still attached keeps its folder.
    fn clear(&self) -> Result<()> {
        self.recipe.at(&self.work)?;
        self.recipe.at(&self.staging)?;
        let detached = if self.mount.exists() {
            self.machine
                .run_now(&self.line(&self.recipe.commands.detach)?)
        } else {
            Ok(())
        };
        let staging = remove_path(&self.staging);
        let work = remove_path(&self.work);
        staging.and(work).map_err(|left| match detached {
            Ok(()) => left,
            Err(error) => left.context(format!("{error:#}")),
        })
    }

    async fn run(&self, command: &[String]) -> Result<()> {
        self.machine.run(&self.line(command)?).await
    }

    async fn fill(&self, label: &str, destination: &Path, progress: &ProgressSink) -> Result<()> {
        let AppRecipe {
            url,
            commands,
            progress: steps,
            ..
        } = self.recipe;
        self.create()?;
        progress.report(&*steps.download);
        let told = |percent: u64| {
            let percent = percent.to_string();
            progress.report(fill(&steps.download_part, &[("percent", &percent)]));
        };
        self.machine
            .download(label, url, &self.image, &told)
            .await?;
        progress.report(&*steps.check);
        self.run(&commands.attach).await?;
        self.recipe.present(&self.app)?;
        self.run(&commands.check_image).await?;
        progress.report(&*steps.copy);
        self.run(&commands.copy).await?;
        self.recipe.present(&self.staged)?;
        self.run(&commands.check_copy).await?;
        match renameat_with(CWD, &self.staged, CWD, destination, RenameFlags::NOREPLACE) {
            // An app that appeared there meanwhile is kept, and used like any other.
            Err(Errno::EXIST) => self.recipe.present(destination),
            published => published.with_context(|| format!("publishing {}", destination.display())),
        }
    }
}

impl<M: Machine> Drop for Workspace<M> {
    fn drop(&mut self) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a drop cannot fail, and the next install clears the leftovers or fails"
        )]
        let _ = self.clear();
    }
}

impl AppRecipe {
    /// Fails on a link, which is never followed or replaced.
    fn at(&self, path: &Path) -> Result<bool> {
        match path.symlink_metadata() {
            Ok(meta) if meta.is_symlink() => {
                bail!(fill(&self.linked, &[("destination", path_text(path)?)]))
            }
            Ok(_) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    fn present(&self, path: &Path) -> Result<()> {
        ensure!(self.at(path)?, "{} is missing", path.display());
        Ok(())
    }
}

impl AppInstaller {
    pub(crate) fn new(folder: PathBuf, settings: InstallSettings, host: HostEnvironment) -> Self {
        AppInstaller {
            folder,
            settings,
            host,
            transport: Transport::default(),
        }
    }

    fn absolute(&self) -> Result<AppInstaller> {
        std::fs::create_dir_all(&self.folder)
            .with_context(|| format!("creating {}", self.folder.display()))?;
        let folder = std::path::absolute(&self.folder)
            .with_context(|| format!("resolving {}", self.folder.display()))?;
        Ok(AppInstaller {
            folder,
            ..self.clone()
        })
    }

    pub(crate) async fn install_app(
        &self,
        recipe: &'static AppRecipe,
        label: &str,
        destination: &Path,
        progress: &ProgressSink,
    ) -> Result<()> {
        let this = self.absolute()?;
        install(&this, &this.folder, recipe, label, destination, progress)
            .await
            .with_context(|| format!("installing {label}"))
    }
}

const CLEARING: &str = "clearing the install's folders";

async fn cleared<M: Machine>(
    machine: &M,
    folder: &Path,
    recipe: &'static AppRecipe,
    destination: &Path,
) -> Result<Workspace<M>> {
    let workspace = Workspace::open(machine, folder, recipe, destination).await?;
    // Detaching blocks. When this is abandoned it runs on, and keeps the lock until it ends.
    blocking(CLEARING, move || workspace.clear().map(|()| workspace)).await
}

async fn install<M: Machine>(
    machine: &M,
    folder: &Path,
    recipe: &'static AppRecipe,
    label: &str,
    destination: &Path,
    progress: &ProgressSink,
) -> Result<()> {
    let workspace = cleared(machine, folder, recipe, destination).await?;
    // Another EVY can have installed it while this one waited.
    if recipe.at(destination)? {
        return Ok(());
    }
    let installed = workspace.fill(label, destination, progress).await;
    let cleaned = blocking(CLEARING, move || workspace.clear()).await;
    match (installed, cleaned) {
        (Err(error), Err(left)) => Err(error.context(format!("{left:#}"))),
        (installed, cleaned) => installed.and(cleaned),
    }
}

#[cfg(test)]
mod tests;
