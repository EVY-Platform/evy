//! Every tool of the computer together: looked at, looked up, installed, updated and removed.

use evy_contracts::installs::Source;

use super::site::{Computer, FX, lines};
use super::updates::{put_pi, with};
use crate::deps::manager::{Looked, WantedUpdate};
use crate::deps::progress::ProgressSink;
use crate::deps::provider::{Resolved, UpdateProgress, UpdateWay};

/// The version of each tool that is there.
fn versions(looked: &[Looked]) -> Vec<(&str, &str)> {
    let programs = looked.iter().filter_map(|looked| looked.program.as_ref());
    programs
        .map(|found| (found.tool.as_str(), found.version.as_deref().unwrap()))
        .collect()
}

#[tokio::test]
async fn a_look_finds_each_tool_after_those_it_needs_and_installs_nothing() {
    let computer = Computer::new().await;
    let manager = computer.manager();
    let names: Vec<&str> = manager.tools().iter().map(|t| t.name.as_str()).collect();
    let at = |name| names.iter().position(|n| *n == name).unwrap();
    assert!(
        at("node") < at("pi") && at("pi") < at("pi-acp"),
        "{names:?}"
    );
    assert!(!names.contains(&"ollama"), "its server is elsewhere");
    assert_eq!(versions(&manager.look().await.unwrap()), []);

    computer.put_node(&FX.newest);
    put_pi(&computer, "1.10.0");
    let looked = manager.look().await.unwrap();
    assert_eq!(
        versions(&looked),
        [("node", FX.newest.as_str()), ("pi", "1.10.0")]
    );
    let pi = looked.iter().find(|looked| looked.tool == "pi").unwrap();
    assert_eq!(pi.way, Some(UpdateWay::Official(None)));
    assert_eq!(computer.site.asked(), [""; 0]);
}

#[tokio::test]
async fn one_tool_that_cannot_be_looked_up_leaves_the_others() {
    let computer = Computer::new().await;
    computer
        .site
        .serve("/1/api/installer/releases/latest", "{}");
    let manager = computer.manager();
    let newest = manager.newest().await;
    assert_eq!(newest.len(), manager.tools().len());
    let of = |name: &str| {
        let at = manager.tools().iter().position(|tool| tool.name == name);
        newest[at.unwrap()].as_deref()
    };
    assert_eq!(of("hermes"), Ok("1.1.1"));
    let error = of("pi").unwrap_err();
    assert!(
        error.starts_with("The latest version of Pi could"),
        "{error}"
    );
}

#[tokio::test]
async fn an_install_brings_what_the_tool_needs_and_a_removal_leaves_it() {
    let computer = Computer::new().await;
    let manager = computer.manager();
    let (progress, mut steps) = ProgressSink::channel();
    let installed = manager.install("pi", &progress).await;
    installed.result.unwrap();
    let versions_now = [("node", FX.newest.as_str()), ("pi", "1.11.0")];
    assert_eq!(versions(&installed.now), versions_now);
    let mut programs = installed
        .now
        .iter()
        .map(|now| now.program.as_ref().unwrap());
    assert!(programs.all(|program| program.source == Source::InstalledByEvy));
    let first = steps.try_recv().unwrap();
    assert!(first.starts_with("installing Node.js: "), "{first}");

    let manager = computer.manager();
    let hermes = manager.install("hermes", &ProgressSink::discard()).await;
    hermes.result.unwrap();
    let removed = manager.remove("hermes").await;
    removed.result.unwrap();
    assert_eq!(versions(&removed.now), []);
    assert_eq!(versions(&manager.look().await.unwrap()), versions_now);
}

#[tokio::test]
async fn an_update_another_host_made_meanwhile_is_not_made_again() {
    let computer = Computer::new().await;
    computer.put_node(&FX.newest);
    put_pi(&computer, "1.10.0");
    let script = with(&FX.pi_updater, "version", "1.11.0");
    computer.site.serve("/1/install.sh", script);
    let (one, other) = (computer.manager(), computer.manager());
    let looked = one.look().await.unwrap();
    let pi = looked.into_iter().find(|looked| looked.tool == "pi");
    let wanted = WantedUpdate {
        current: pi.unwrap().program.unwrap(),
        latest: "1.11.0".to_owned(),
    };
    for host in [one, other] {
        let updated = host.update(&wanted, &UpdateProgress::discard()).await;
        updated.result.unwrap();
        assert_eq!(versions(&updated.now), [("pi", "1.11.0")]);
        let source = updated.now[0].program.as_ref().unwrap().source;
        assert_eq!(source, Source::Found);
    }
    assert_eq!(computer.calls().len(), 1, "one installer ran");
}

#[tokio::test]
async fn a_failed_change_says_why_and_what_is_there() {
    let computer = Computer::new().await;
    let manager = computer.manager();
    computer.site.replace("install.sh", lines(&FX.hermes_fails));
    let failed = manager.install("hermes", &ProgressSink::discard()).await;
    let message = failed.result.unwrap_err().message;
    assert!(
        message.starts_with(
            "Hermes could not be installed: its installer failed at “installing dependencies”"
        ),
        "{message}"
    );
    assert_eq!(versions(&failed.now), []);

    computer.put_node(&FX.newest);
    let looked = manager.look().await.unwrap();
    let node = looked.into_iter().find(|looked| looked.tool == "node");
    let node = node.unwrap().program.unwrap();
    let failed = manager.remove("node").await;
    let message = failed.result.unwrap_err().message;
    assert!(message.contains("EVY did not install"), "{message}");
    assert_eq!(versions(&failed.now), [("node", FX.newest.as_str())]);

    let gone = Resolved {
        program: computer.path("gone"),
        ..node
    };
    let wanted = WantedUpdate {
        current: gone,
        latest: "99.0.0".to_owned(),
    };
    let failed = manager.update(&wanted, &UpdateProgress::discard()).await;
    let message = failed.result.unwrap_err().message;
    assert!(message.ends_with("Nothing was changed."), "{message}");
}
