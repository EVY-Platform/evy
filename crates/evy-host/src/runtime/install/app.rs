//! Installs an application the owner lacks from its maker's disk image, for the owner alone and
//! without administrator rights. `config/runtimes/browser.json` (`app_install`) says what to
//! install, and holds every address, command and text.
//!
//! | step | what happens |
//! | --- | --- |
//! | lock | the installs lock is held throughout: one install at a time |
//! | download | to a private work folder in EVY's installs, no larger than `install.max_app_bytes`. The image has no pinned hash (its maker replaces it with every release): the signature is what is checked |
//! | attach, check | the image is attached read-only and the app in it must meet the recipe's signature requirement before anything is copied |
//! | copy, check | to a private staging folder beside the destination, where the copy must meet the requirement too |
//! | publish | one rename. An app or a link already at the destination is never replaced |
//! | clean up | the image is detached and both folders removed when the install ends, fails or is dropped; the next install removes what a killed one left |

use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result, bail, ensure};
use async_trait::async_trait;
use serde::Deserialize;

use super::{Installer, TOOLCHAIN, lock, remove_path, sha256_hex};
use crate::config::create_private_dir;
use crate::contracts::fill;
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
    fn run_now(&self, argv: &[String]);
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

    fn run_now(&self, argv: &[String]) {
        let Some((program, args)) = argv.split_first() else {
            return;
        };
        let Ok(env) = self.host.child(&[], &[], &[]) else {
            return;
        };
        let mut command = std::process::Command::new(program);
        command
            .args(args)
            .env_clear()
            .envs(env)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let Ok(mut child) = command.spawn() else {
            return;
        };
        let group = child.id();
        let (ended, end) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = child.wait();
            let _ = ended.send(());
        });
        if end.recv_timeout(self.settings.cleanup_timeout).is_err() {
            process::signal_group(group, libc::SIGKILL);
        }
    }
}

/// The folders of one install, and the image attached in them. Dropping it detaches the image
/// and removes them.
struct Workspace<M: Machine> {
    machine: M,
    work: PathBuf,
    mount: PathBuf,
    staging: PathBuf,
    detach: Vec<String>,
}

impl<M: Machine> Workspace<M> {
    /// Creates the folders, owner-only, once what a killed install left in them is gone.
    fn create(self) -> Result<Self> {
        self.clear();
        create_private_dir(&self.mount)?;
        create_private_dir(&self.work)?;
        create_private_dir(&self.staging)?;
        Ok(self)
    }

    fn clear(&self) {
        if self.mount.exists() {
            self.machine.run_now(&self.detach);
        }
        for folder in [&self.staging, &self.work] {
            let _ = remove_path(folder);
        }
    }
}

impl<M: Machine> Drop for Workspace<M> {
    fn drop(&mut self) {
        self.clear();
    }
}

impl Installer {
    /// Installs `recipe`'s app, which messages call `label`, at `destination`.
    pub(crate) async fn install_app(
        &self,
        recipe: &AppRecipe,
        label: &str,
        destination: &Path,
        progress: &ProgressSink,
    ) -> Result<()> {
        let this = self.absolute()?;
        install(&this, &this.installs, recipe, label, destination, progress)
            .await
            .with_context(|| format!("installing {label}"))
    }
}

/// Whether something is at `destination` already. Fails on a link, which is never followed or
/// replaced.
fn taken(recipe: &AppRecipe, destination: &Path) -> Result<bool> {
    match destination.symlink_metadata() {
        Ok(meta) if meta.is_symlink() => {
            bail!(fill(
                &recipe.linked,
                &[("destination", path_text(destination)?)]
            ))
        }
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("reading {}", destination.display())),
    }
}

async fn install<M: Machine>(
    machine: &M,
    installs: &Path,
    recipe: &AppRecipe,
    label: &str,
    destination: &Path,
    progress: &ProgressSink,
) -> Result<()> {
    let _lock = lock(&installs.join(&TOOLCHAIN.layout.lock)).await?;
    // Another EVY can have installed it while this one waited.
    if taken(recipe, destination)? {
        return Ok(());
    }
    let work = installs.join(&recipe.files.work);
    let mount = work.join(&recipe.files.mount);
    let image = work.join(&recipe.files.image);
    let mut id = sha256_hex(path_text(installs)?.as_bytes());
    id.truncate(TOOLCHAIN.layout.identity_chars);
    let staging = (destination.parent().context("no destination")?)
        .join(fill(&recipe.files.staging, &[("id", &id)]));
    let app = mount.join(&recipe.app);
    let staged = staging.join(&recipe.app);
    let values = [
        ("image", path_text(&image)?),
        ("mount", path_text(&mount)?),
        ("app", path_text(&app)?),
        ("staged", path_text(&staged)?),
        ("requirement", recipe.requirement.as_str()),
    ];
    let line =
        |command: &[String]| -> Vec<String> { command.iter().map(|a| fill(a, &values)).collect() };
    let commands = &recipe.commands;
    let workspace = Workspace {
        machine: machine.clone(),
        work,
        mount: mount.clone(),
        staging,
        detach: line(&commands.detach),
    };
    let workspace = tokio::task::spawn_blocking(move || workspace.create())
        .await
        .context("preparing the install's folders")??;

    let installed = async {
        progress.report(&*recipe.progress.download);
        machine.download(label, &recipe.url, &image).await?;
        progress.report(&*recipe.progress.check);
        machine.run(&line(&commands.attach)).await?;
        machine.run(&line(&commands.check_image)).await?;
        progress.report(&*recipe.progress.copy);
        machine.run(&line(&commands.copy)).await?;
        machine.run(&line(&commands.check_copy)).await?;
        if !taken(recipe, destination)? {
            // Fails, rather than replaces, when an app appears there first.
            std::fs::rename(&staged, destination)
                .with_context(|| format!("publishing {}", destination.display()))?;
        }
        Ok(())
    }
    .await;
    // Detaching blocks.
    let _ = tokio::task::spawn_blocking(move || drop(workspace)).await;
    installed
}

#[cfg(test)]
mod tests;
