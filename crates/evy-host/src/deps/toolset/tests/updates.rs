//! A copy that is there is brought up to date, goes back when the new version does not work, and is
//! removed when EVY installed it.

use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

use evy_contracts::fill;
use evy_contracts::installs::Source;

use super::site::{Computer, FX, lines};
use crate::deps::installs::{InstallHolds, Installs, Look};
use crate::deps::progress::ProgressSink;
use crate::deps::provider::{
    AfterFailure, FailedUpdate, Maintained as _, Provider as _, Resolved, Servers, UpdateProgress,
    UpdateWay,
};

const LAUNCHER: &str = ".local/bin/hermes";
const CHECKOUT: &str = ".hermes/hermes-agent";

async fn located(computer: &Computer, tool: &str) -> Resolved {
    let found = computer.tool(tool).locate(&[]).await.unwrap();
    found.unwrap_or_else(|| panic!("{tool} is not there"))
}

async fn update(computer: &Computer, tool: &str) -> Result<Resolved, FailedUpdate> {
    let current = located(computer, tool).await;
    let tool = computer.tool(tool);
    tool.update(&current, &[], &UpdateProgress::discard()).await
}

/// `script`, with `value` as what it names `{name}`.
pub(super) fn with(script: &[String], name: &str, value: &str) -> String {
    fill(&lines(script), &[(name, value)])
}

fn read(computer: &Computer, path: &str) -> String {
    std::fs::read_to_string(computer.path(path)).unwrap()
}

/// What an update keeps while it runs, and nothing else ever does.
fn kept(computer: &Computer, tool: &str) -> [bool; 3] {
    let work = computer.config.layout().system_install_dir(tool);
    ["kept", "kept.json", ""].map(|end| work.with_extension(end).exists())
}

/// Pi as its official installer leaves it, or as npm does.
pub(super) fn put_pi(computer: &Computer, version: &str) {
    let launcher = computer.put(".pi/agent/bin/pi", &FX.managed_pi);
    computer.put(".pi/agent/install/current-version", "");
    std::fs::write(computer.path(".pi/agent/install/current-version"), version).unwrap();
    std::fs::create_dir_all(computer.path(".local/bin")).unwrap();
    symlink(launcher, computer.path(".local/bin/pi")).unwrap();
}

/// Hermes 1.1.0 as its official installer leaves it, with something of the owner's in its checkout.
fn put_hermes(computer: &Computer, runs: &str) {
    computer.put(LAUNCHER, runs);
    computer.put(&format!("{CHECKOUT}/.git/HEAD"), "");
    computer.put(&format!("{CHECKOUT}/theirs"), "");
    std::fs::write(computer.path(&format!("{CHECKOUT}/source")), "old\n").unwrap();
}

const OLD_HERMES: &str = "echo 'Hermes Agent v1.1.0'";

fn serve_hermes(computer: &Computer, runs: &str) {
    let script = with(&FX.hermes_updater, "runs", runs);
    computer.site.serve("/2/install.sh", script);
}

#[tokio::test]
async fn an_official_copy_the_owner_installed_is_updated_and_stays_theirs() {
    let computer = Computer::new().await;
    put_pi(&computer, "1.10.0");
    let script = with(&FX.pi_updater, "version", "1.11.0");
    computer.site.serve("/1/install.sh", script);
    let (pi, before) = (computer.tool("pi"), located(&computer, "pi").await);
    assert_eq!(pi.update_way(&before).unwrap(), UpdateWay::Official(None));
    let (updating, mut steps) = ProgressSink::channel();
    let progress = UpdateProgress {
        updating,
        ..UpdateProgress::discard()
    };
    let updated = pi.update(&before, &[], &progress).await.unwrap();
    assert_eq!(updated.version.as_deref(), Some("1.11.0"));
    assert_eq!(updated.source, Source::Found);
    assert_eq!(located(&computer, "pi").await, updated);
    assert_eq!(kept(&computer, "pi"), [false; 3]);
    let shown: Vec<String> = std::iter::from_fn(|| steps.try_recv().ok()).collect();
    assert!(shown.iter().any(|step| step.contains("aside")), "{shown:?}");
    // Its installer updates the first one on its `PATH`, whatever folder Node.js is in.
    let first = computer.path(".local/bin/pi").display().to_string();
    assert_eq!(computer.calls(), [format!("updating {first}")]);

    let again = update(&computer, "pi").await.unwrap_err();
    let told = "Pi could not be updated: it is still version 1.11.0. The earlier version is back.";
    assert_eq!(again.message("Pi"), told);
}

/// The official installer takes npm's copy away with its command, and links none in its place.
#[tokio::test]
async fn a_pi_from_npm_keeps_its_command() {
    let computer = Computer::new().await;
    let package = ".local/lib/node_modules/@earendil-works/pi-coding-agent/cli.js";
    let program = computer.put(package, "echo 1.10.0");
    std::fs::create_dir_all(computer.path(".local/bin")).unwrap();
    let command = computer.path(".local/bin/pi");
    symlink(&program, &command).unwrap();
    let script = with(&FX.pi_updater, "version", "1.11.0");
    computer.site.serve("/1/install.sh", script + "false\n");
    let failed = update(&computer, "pi").await.unwrap_err();
    assert!(matches!(failed.after, AfterFailure::WentBack), "{failed:?}");
    assert_eq!(std::fs::read_link(&command).unwrap(), program);
    assert!(!computer.path(".pi/agent/bin/pi").exists());

    let script = with(&FX.pi_updater, "version", "1.11.0");
    computer.site.serve("/1/install.sh", script);
    let updated = update(&computer, "pi").await.unwrap();
    assert_eq!(updated.version.as_deref(), Some("1.11.0"));
    let launcher = computer.path(".pi/agent/bin/pi");
    assert_eq!(std::fs::read_link(&command).unwrap(), launcher);
}

/// `npm` as the site's Node.js has it, for a package of `version`.
fn put_npm(computer: &Computer, version: &str) {
    let npm = lines(&FX.node["bin/npm"]).replace("0.0.36", version);
    computer.put(&format!("{}/npm", FX.node_folder), &npm);
}

#[tokio::test]
async fn a_copy_evy_installed_stays_evys_after_an_update_and_after_going_back() {
    let computer = Computer::new().await;
    computer.put_node(&FX.newest);
    computer.put(".local/bin/pi", "echo 1.11.0");
    put_npm(&computer, "0.0.36");
    computer.ensure("pi-acp").await.unwrap();
    let needs = [computer.path(&FX.node_folder)];
    let adapter = computer.tool("pi-acp");
    for (published, after) in [("0.0.37", "0.0.37"), ("none", "0.0.37")] {
        put_npm(&computer, published);
        let before = located(&computer, "pi-acp").await;
        let updated = adapter
            .update(&before, &needs, &UpdateProgress::discard())
            .await;
        assert_eq!(updated.is_ok(), published == after, "{updated:?}");
        let now = located(&computer, "pi-acp").await;
        assert_eq!(now.version.as_deref(), Some(after));
        assert_eq!(now.source, Source::InstalledByEvy, "{published}");
    }
}

#[tokio::test]
async fn an_update_that_does_not_work_goes_back_to_what_was_there() {
    for runs in ["exit 1", "echo Hermes Agent v1.1.0"] {
        let computer = Computer::new().await;
        put_hermes(&computer, OLD_HERMES);
        serve_hermes(&computer, runs);
        let before = located(&computer, "hermes").await;
        let (going_back, mut steps) = ProgressSink::channel();
        let progress = UpdateProgress {
            going_back,
            ..UpdateProgress::discard()
        };
        let hermes = computer.tool("hermes");
        let failed = hermes.update(&before, &[], &progress).await.unwrap_err();
        assert!(matches!(failed.after, AfterFailure::WentBack), "{failed:?}");
        assert!(steps.try_recv().unwrap().contains("back"));
        assert_eq!(computer.calls(), ["updating"]);
        assert_eq!(located(&computer, "hermes").await, before);
        assert_eq!(read(&computer, &format!("{CHECKOUT}/source")), "old\n");
        for (path, there) in [("theirs", true), ("added", false)] {
            let path = format!("{CHECKOUT}/{path}");
            assert_eq!(computer.path(&path).exists(), there, "{path}");
        }
        let added = computer.path(".local/bin/hermes-acp");
        assert!(!added.exists(), "it was not there before");
        assert_eq!(kept(&computer, "hermes"), [false; 3]);
    }
}

#[tokio::test]
async fn an_update_whose_download_stops_changes_nothing() {
    let computer = Computer::new().await;
    put_hermes(&computer, OLD_HERMES);
    computer.site.gone.store(true, Ordering::SeqCst);
    let failed = update(&computer, "hermes").await.unwrap_err();
    assert_eq!(
        failed.message("Hermes"),
        "Hermes could not be updated: the download of its installer stopped. Nothing was changed."
    );
    assert_eq!(kept(&computer, "hermes"), [false; 3]);
}

#[tokio::test]
async fn an_update_that_never_ended_is_undone_at_the_next_look() {
    let computer = Computer::new().await;
    put_hermes(&computer, OLD_HERMES);
    let before = located(&computer, "hermes").await;
    let changes = with(&FX.hermes_updater, "runs", "echo Hermes Agent v1.1.1");
    let script = changes + &lines(&FX.waiting_installer);
    computer.site.serve("/2/install.sh", script);
    computer.make_fifo("go");
    let hermes = computer.tool("hermes");
    let progress = UpdateProgress::discard();
    tokio::select! {
        ended = hermes.update(&before, &[], &progress) => panic!("{ended:?}"),
        _ = computer.installer() => {}
    }
    assert_eq!(read(&computer, &format!("{CHECKOUT}/source")), "new\n");
    assert_eq!(kept(&computer, "hermes"), [true; 3]);

    // The host that starts next has only what is on the disk.
    assert_eq!(located(&computer, "hermes").await, before);
    assert_eq!(read(&computer, &format!("{CHECKOUT}/source")), "old\n");
    assert_eq!(kept(&computer, "hermes"), [false; 3]);
}

/// The new version took something away that the one before it needs and EVY did not keep.
#[tokio::test]
async fn a_version_that_cannot_be_put_back_is_an_error_until_one_works() {
    let computer = Computer::new().await;
    let library = computer.put("library", "");
    let runs = format!("[ -e '{}' ] && {OLD_HERMES}", library.display());
    put_hermes(&computer, &runs);
    serve_hermes(&computer, &format!("rm -f {}; exit 1", library.display()));
    let failed = update(&computer, "hermes").await.unwrap_err();
    assert!(matches!(failed.after, AfterFailure::Lost(_)), "{failed:?}");
    let message = failed.message("Hermes");
    assert!(message.contains("could not be put back: "), "{message}");
    assert_eq!(read(&computer, &format!("{CHECKOUT}/source")), "old\n");
    let hermes = computer.tool("hermes");
    hermes.locate(&[]).await.unwrap_err();
    assert_eq!(kept(&computer, "hermes"), [true, true, false]);

    // What the owner repaired is theirs, and nothing is put over it.
    let theirs = "echo 'Hermes Agent v1.2.0'";
    computer.put(LAUNCHER, theirs);
    let now = located(&computer, "hermes").await;
    assert_eq!(now.version.as_deref(), Some("1.2.0"));
    assert_eq!(kept(&computer, "hermes"), [false; 3]);
}

#[tokio::test]
async fn a_copy_evy_cannot_update_is_left_alone_with_the_reason() {
    let mut computer = Computer::new().await;
    let elsewhere = computer.put("usr/local/bin/hermes", OLD_HERMES);
    let refused = async |computer: &Computer, tool: &str, program: PathBuf| {
        let current = located(computer, tool).await;
        assert_eq!(current.program, program);
        let provider = computer.tool(tool);
        let UpdateWay::NotByEvy(reason) = provider.update_way(&current).unwrap() else {
            panic!("{current:?} can be updated");
        };
        assert!(reason.contains(program.to_str().unwrap()), "{reason}");
        let failed = provider
            .update(&current, &[], &UpdateProgress::discard())
            .await
            .unwrap_err();
        assert!(
            matches!(failed.after, AfterFailure::Unchanged),
            "{failed:?}"
        );
        assert_eq!(failed.error.to_string(), reason);
        assert_eq!(located(computer, tool).await, current);
        reason
    };
    refused(&computer, "hermes", elsewhere).await;

    // `uv` links what it installs where the official installer has its launcher.
    let uv = computer.put(".local/share/uv/tools/hermes/bin/hermes", OLD_HERMES);
    let link = computer.path(LAUNCHER);
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    symlink(uv, &link).unwrap();
    computer.put(&format!("{CHECKOUT}/.git/HEAD"), "");
    refused(&computer, "hermes", link.clone()).await;

    // A launcher without the official checkout is of a checkout elsewhere.
    std::fs::remove_dir_all(computer.path(CHECKOUT)).unwrap();
    std::fs::remove_file(&link).unwrap();
    computer.put(LAUNCHER, OLD_HERMES);
    refused(&computer, "hermes", link.clone()).await;

    // A formula of another line is not the one EVY upgrades.
    let homebrew = computer.homebrew();
    computer.put(&format!("{homebrew}/bin/brew"), "exit 1");
    let cellar = format!("{homebrew}/Cellar/node@24/24.24.0/bin");
    computer.put(&format!("{cellar}/npm"), "");
    let node = computer.put(&format!("{cellar}/node"), "echo v24.24.0");
    let bin = computer.path(&format!("{homebrew}/bin"));
    symlink(&node, bin.join("node")).unwrap();
    symlink(node.with_file_name("npm"), bin.join("npm")).unwrap();
    refused(&computer, "node", bin.join("node")).await;

    put_hermes(&computer, OLD_HERMES);
    computer.set("EVY_HERMES", &link);
    let reason = refused(&computer, "hermes", link).await;
    assert!(reason.contains("EVY_HERMES"), "{reason}");
    assert_eq!(computer.site.asked(), [""; 0]);
}

/// Node.js 26.9.0 from a Homebrew whose next one runs `runs`.
fn put_brew(computer: &Computer, runs: &str) -> PathBuf {
    let homebrew = computer.homebrew();
    let keg = format!("{homebrew}/Cellar/node/26.9.0");
    let bin = computer.path(&format!("{homebrew}/bin"));
    std::fs::create_dir_all(&bin).unwrap();
    for (name, script) in [("node", "echo v26.9.0"), ("npm", "")] {
        let program = computer.put(&format!("{keg}/bin/{name}"), script);
        symlink(program, bin.join(name)).unwrap();
    }
    let brew = fill(&lines(&FX.brew), &[("prefix", homebrew), ("runs", runs)]);
    computer.put(&format!("{homebrew}/bin/brew"), &brew);
    bin.join("node")
}

#[tokio::test]
async fn a_homebrew_copy_is_upgraded_by_homebrew() {
    let computer = Computer::new().await;
    let node = put_brew(&computer, "echo v26.15.1");
    let before = located(&computer, "node").await;
    assert_eq!(before.program, node);
    let way = computer.tool("node").update_way(&before).unwrap();
    assert_eq!(way, UpdateWay::Homebrew(Servers::EndAfter));
    let updated = update(&computer, "node").await.unwrap();
    assert_eq!(updated.version.as_deref(), Some("26.15.1"));
    assert_eq!((updated.program, updated.source), (node, Source::Found));
    let upgraded = ["brew update keeps=1", "brew upgrade --formula node keeps=1"];
    assert_eq!(computer.calls(), upgraded);
    assert_eq!(computer.site.asked(), [""; 0]);
}

#[tokio::test]
async fn a_homebrew_upgrade_that_does_not_work_goes_back_to_the_earlier_version() {
    let computer = Computer::new().await;
    put_brew(&computer, "exit 1");
    let before = located(&computer, "node").await;
    let failed = update(&computer, "node").await.unwrap_err();
    assert!(matches!(failed.after, AfterFailure::WentBack), "{failed:?}");
    assert_eq!(located(&computer, "node").await, before);
    let cellar = computer.path(&format!("{}/Cellar/node", computer.homebrew()));
    assert_eq!(std::fs::read_dir(cellar).unwrap().count(), 1);
    let back = [
        "brew unlink node keeps=1",
        "brew link --overwrite --formula node keeps=1",
        "brew postinstall node keeps=1",
    ];
    assert_eq!(computer.calls()[2..], back);
}

#[tokio::test]
async fn only_what_evy_installed_is_removed() {
    let computer = Computer::new().await;
    let hermes = computer.tool("hermes");
    let theirs = Resolved {
        source: Source::InstalledByEvy,
        ..{
            put_hermes(&computer, OLD_HERMES);
            located(&computer, "hermes").await
        }
    };
    let error = hermes.remove(&theirs).await.unwrap_err().to_string();
    assert!(error.contains("did not install"), "{error}");
    assert_eq!(located(&computer, "hermes").await.source, Source::Found);
    for path in [".hermes", ".local"] {
        std::fs::remove_dir_all(computer.path(path)).unwrap();
    }

    computer.ensure("hermes").await.unwrap();
    let evys = located(&computer, "hermes").await;
    assert_eq!(evys.source, Source::InstalledByEvy);
    let own = computer.put(".local/share/evy-hermes/config.yaml", "");
    let profile = computer.put(".hermes/config.yaml", "");
    let other = computer.put(".local/bin/other", "");
    hermes.remove(&evys).await.unwrap();
    assert!(!evys.program.exists() && !own.exists());
    assert!(profile.exists() && other.exists());

    // The next install starts afresh.
    let settings = computer.config.settings.install();
    let hermes = std::sync::Arc::new(hermes);
    let holds = InstallHolds::default();
    let mut installs = Installs::new(("hermes", "Hermes"), hermes, settings, &holds);
    assert_eq!(installs.look(&[]).await.unwrap(), Look::Missing);
    computer.ensure("hermes").await.unwrap();
}

/// Everything npm runs on Node.js, and it is always in use.
#[tokio::test]
async fn a_tool_whose_spec_says_not_how_is_not_removed() {
    let computer = Computer::new().await;
    computer.ensure("node").await.unwrap();
    let node = located(&computer, "node").await;
    let error = computer.tool("node").remove(&node).await.unwrap_err();
    assert!(error.to_string().contains("cannot remove"), "{error}");
    assert_eq!(located(&computer, "node").await, node);
}
