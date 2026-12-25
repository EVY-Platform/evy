//! The latest version of each tool, where its makers publish it.

use super::site::{Computer, FX};
use crate::deps::provider::Maintained as _;

/// Where the packaged specs look, on the site of these tests.
const PI: &str = "/1/api/installer/releases/latest";
const HERMES: &str = "/4/NousResearch/hermes-agent/releases/latest";
const NODE: &str = "/0/dist/index.json";

async fn refused(computer: &Computer, tool: &str) -> String {
    let error = computer.tool(tool).newest().await.unwrap_err();
    format!("{error:#}")
}

#[tokio::test]
async fn the_newest_version_is_read_where_its_makers_publish_it() {
    let computer = Computer::new().await;
    for (tool, version, asked) in [
        ("node", FX.newest.as_str(), NODE),
        ("pi", "1.11.0", PI),
        ("pi-acp", "0.0.36", "/3/pi-acp/latest"),
        (
            "chrome-devtools-mcp",
            "1.17.0",
            "/3/chrome-devtools-mcp/latest",
        ),
        ("hermes", "1.1.1", HERMES),
    ] {
        assert_eq!(computer.tool(tool).newest().await.unwrap(), version);
        assert_eq!(computer.site.asked().last().unwrap(), asked);
    }
    assert_eq!(computer.site.asked().len(), 5, "no redirect is followed");
    assert!(!computer.path(".local").exists());
    let work = computer.config.layout().system_install_dir("node");
    assert!(!work.exists(), "a running install may be using it");
}

#[tokio::test]
async fn an_answer_that_names_no_version_is_an_error() {
    let computer = Computer::new().await;
    for (answer, says) in [
        ("<html>", "reading what"),
        ("{}", "/version"),
        (r#"{"version":11}"#, "/version"),
        (r#"{"version":"latest"}"#, "latest"),
        (r#"{"version":"11"}"#, "\"11\""),
        (r#"{"version":"1.2.0-/../x"}"#, "/../x"),
    ] {
        computer.site.serve(PI, answer);
        let error = refused(&computer, "pi").await;
        assert!(error.contains(says), "{answer}: {error}");
    }
    computer
        .site
        .serve(NODE, r#"[{"version":"v27.1.0","lts":false}]"#);
    let error = refused(&computer, "node").await;
    assert!(error.contains("no long-term release"), "{error}");
}

/// A sign-in page or a renamed repository answers too.
#[tokio::test]
async fn a_release_page_that_leads_elsewhere_is_an_error() {
    let computer = Computer::new().await;
    for to in ["/login", "/4/other/releases/tag/v1.1.1"] {
        computer.site.redirect(HERMES, to);
        let error = refused(&computer, "hermes").await;
        assert!(error.contains(to), "{error}");
    }
    computer.site.serve(HERMES, "a page");
    let error = refused(&computer, "hermes").await;
    assert!(error.contains("leads nowhere"), "{error}");
}

#[tokio::test]
async fn an_answer_that_is_too_large_or_missing_is_an_error() {
    let computer = Computer::new().await;
    computer.site.serve(PI, "[".repeat(1 << 21));
    let error = refused(&computer, "pi").await;
    assert!(error.contains("larger than allowed"), "{error}");
    computer
        .site
        .gone
        .store(true, std::sync::atomic::Ordering::SeqCst);
    for tool in ["pi", "node"] {
        let error = refused(&computer, tool).await;
        assert!(error.contains("404"), "{error}");
    }
}
