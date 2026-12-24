//! What EVY needs of an agent against what the agent advertises.

use evy_contracts::ACP;
use evy_host::acp::{Unfit, UnfitInstall};

use super::*;

/// What the contract does not give the runtime is not used, whatever the agent says it has.
#[tokio::test]
async fn a_feature_the_contract_lacks_is_not_used_though_advertised() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = spawn_needing(dir.path(), &[], &[Feature::SessionLoad]).await;
    assert_eq!(a.info.advertised, Feature::ALL);
    let line = wait_log(&mut a.logs, |l| l.message.contains("not used by EVY")).await;
    assert_eq!(line.level, LogLevel::Info);
    assert!(
        line.message.ends_with(": steering, session_close"),
        "{line:?}"
    );
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();
    a.conn.close_session(&sid).await.unwrap_err();
    // The agent would refuse this prompt had it been told to close the session.
    let (_, outcome) = collect(a.conn.prompt(&sid, &FX.prompts.still_open)).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    a.conn.shutdown(t()).await;
}

/// Why the agent started with `extra` is not one EVY can use when it `needs` those features.
async fn unfit(extra: &[&str], needs: &[Feature]) -> Unfit {
    let dir = tempfile::tempdir().unwrap();
    let (log, _logs) = LogSink::channel();
    let cmd = command(dir.path(), extra);
    let err = (AcpConnection::spawn(cmd, log, &acp_settings(), needs).await).unwrap_err();
    let unfit = err.downcast_ref::<UnfitInstall>().expect("typed");
    assert_eq!(unfit.agent, FX.agent.name);
    assert_exits(read_pid(dir.path()), FX.timeouts.exit_bound, "the failure").await;
    unfit.why
}

#[tokio::test]
async fn initialize_fails_when_a_needed_feature_is_not_advertised() {
    for feature in Feature::ALL {
        let why = unfit(&["--without", feature.as_str()], &Feature::ALL).await;
        assert_eq!(why, Unfit::Lacks(feature));
    }
}

#[tokio::test]
async fn initialize_fails_when_the_agent_speaks_another_protocol_version() {
    let other = u32::from(ACP.protocol_version) + 1;
    assert_eq!(
        unfit(&["--other-protocol"], &[]).await,
        Unfit::Protocol(other)
    );
}
