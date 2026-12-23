//! Installs an application the owner lacks from its maker's disk image, for the owner alone and
//! without administrator rights. `config/runtimes/browser.json` (`app_install`) says what to
//! install, and holds every address, command and text.
//!
//! | step | what happens |
//! | --- | --- |
//! | lock | the installs lock is held until the folders are gone, by an install that was dropped too: one install at a time |
//! | clear | what an install that did not end cleanly left is detached and removed, or nothing is installed. EVY also does this each time a runtime prepares, with the app installed or not |
//! | download | to a new private work folder in EVY's installs, no larger than `install.max_app_bytes`. The image has no pinned hash (its maker replaces it with every release): the signature is what is checked |
//! | attach, check | the image is attached read-only and the app in it must meet the recipe's signature requirement before anything is copied |
//! | copy, check | to a private staging folder beside the destination, where the copy must meet the requirement too |
//! | publish | one rename that never replaces: an app already at the destination is kept, a link there fails the install |
//! | clean up | the image is detached and both folders removed when the install ends, fails or is dropped. What is left behind fails an install that was not dropped |

use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result, bail, ensure};
use async_trait::async_trait;
use rustix::fs::{CWD, RenameFlags, renameat_with};
use rustix::io::Errno;
use serde::Deserialize;

use super::{Installer, TOOLCHAIN, lock, remove_path, sha256_hex};
use crate::contracts::{FILES, fill};
use crate::runtime::{ProgressSink, path_text, process};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AppRecipe {
    url: String,
    /// The app's name in the image.
    app: String,
    /// `{home}` is the owner's home.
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
    /// In EVY's installs folder; the next two are inside it.
    work: String,
    image: String,
    mount: String,
    /// Beside the destination; `{id}` tells one data folder's from another's.
    staging: String,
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

/// What an app install asks of the machine; a test answers in its place.
#[async_trait]
pub(crate) trait Machine: Clone + Send + Sync + 'static {
    async fn download(&self, name: &str, url: &str, file: &Path) -> Result<()>;
    async fn run(&self, argv: &[String]) -> Result<()>;
    /// Runs `argv` to its end on this thread (an install that is dropped cannot wait otherwise).
    fn run_now(&self, argv: &[String]) -> Result<()>;
}

#[async_trait]
impl Machine for Installer {
    async fn download(&self, name: &str, url: &str, file: &Path) -> Result<()> {
        let limit = Some(self.settings.max_app_bytes);
        self.fetch(name, url, file, limit).await.map(drop)
    }

    async fn run(&self, argv: &[String]) -> Result<()> {
        let env = self.host.child(&[], &[], &[])?;
        Installer::run(self, argv, &self.installs, &env).await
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
            let _ = ended.send(child.wait());
        });
        let limit = self.settings.cleanup_timeout;
        let Ok(status) = end.recv_timeout(limit) else {
            process::signal_group(group, libc::SIGKILL);
            bail!("{} took longer than {limit:?}", argv.join(" "));
        };
        let status = status.with_context(|| format!("running {program}"))?;
        ensure!(status.success(), "{} failed ({status})", argv.join(" "));
        Ok(())
    }
}

/// The folders of one install and the image attached in them, with the installs lock, which is
/// held for as long as they may be used. Dropping it detaches the image and removes them, as far
/// as that goes.
struct Workspace<M: Machine> {
    machine: M,
    recipe: &'static AppRecipe,
    work: PathBuf,
    image: PathBuf,
    mount: PathBuf,
    /// The app in the image.
    app: PathBuf,
    staging: PathBuf,
    /// The app's copy in `staging`.
    staged: PathBuf,
    _lock: std::fs::File,
}

impl<M: Machine> Workspace<M> {
    /// Waits for the installs lock. Creates nothing.
    async fn open(
        machine: &M,
        installs: &Path,
        recipe: &'static AppRecipe,
        destination: &Path,
    ) -> Result<Self> {
        let work = installs.join(&recipe.files.work);
        let mount = work.join(&recipe.files.mount);
        let mut id = sha256_hex(path_text(installs)?.as_bytes());
        id.truncate(TOOLCHAIN.layout.identity_chars);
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
            _lock: lock(&installs.join(&TOOLCHAIN.layout.lock)).await?,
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

    /// Creates the folders, owner-only. Fails when one is there already.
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

    /// Detaches the image and removes the folders, whichever install left them. Fails when
    /// something is left: an image that is still attached keeps its folder.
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
        self.machine.download(label, url, &self.image).await?;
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
        let _ = self.clear();
    }
}

impl AppRecipe {
    /// Whether something is at `path`. Fails on a link, which is never followed or replaced.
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

impl Installer {
    /// Installs `recipe`'s app, which messages call `label`, at `destination`.
    pub(crate) async fn install_app(
        &self,
        recipe: &'static AppRecipe,
        label: &str,
        destination: &Path,
        progress: &ProgressSink,
    ) -> Result<()> {
        let this = self.absolute()?;
        install(&this, &this.installs, recipe, label, destination, progress)
            .await
            .with_context(|| format!("installing {label}"))
    }

    /// Removes what an install of `recipe`'s app that did not end cleanly left, whether or not
    /// the app is installed.
    pub(crate) async fn clear_app(
        &self,
        recipe: &'static AppRecipe,
        destination: &Path,
    ) -> Result<()> {
        let this = self.absolute()?;
        cleared(&this, &this.installs, recipe, destination)
            .await
            .map(drop)
    }
}

/// The workspace, with nothing in it.
async fn cleared<M: Machine>(
    machine: &M,
    installs: &Path,
    recipe: &'static AppRecipe,
    destination: &Path,
) -> Result<Workspace<M>> {
    let workspace = Workspace::open(machine, installs, recipe, destination).await?;
    blocking(move || workspace.clear().map(|()| workspace)).await
}

/// Detaching blocks. An abandoned `work` runs on, and keeps the lock until it ends.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    (tokio::task::spawn_blocking(work).await).context("clearing the install's folders")?
}

async fn install<M: Machine>(
    machine: &M,
    installs: &Path,
    recipe: &'static AppRecipe,
    label: &str,
    destination: &Path,
    progress: &ProgressSink,
) -> Result<()> {
    let workspace = cleared(machine, installs, recipe, destination).await?;
    // Another EVY can have installed it while this one waited.
    if recipe.at(destination)? {
        return Ok(());
    }
    let installed = workspace.fill(label, destination, progress).await;
    let cleaned = blocking(move || workspace.clear()).await;
    match (installed, cleaned) {
        (Err(error), Err(left)) => Err(error.context(format!("{left:#}"))),
        (installed, cleaned) => installed.and(cleaned),
    }
}

#[cfg(test)]
mod tests;
