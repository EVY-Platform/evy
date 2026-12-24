//! What EVY needs of an agent against what the agent advertises.

use evy_host::acp::MissingFeature;

use super::*;

/// What the contract does not give the runtime is not used, whatever the agent says it has.
#[tokio::test]
async fn a_feature_the_contract_lacks_is_not_used_though_advertised() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = spawn_needing(dir.path(), &[], &[Feature::SessionLoad]).await;
    let advertised = [Feature::SessionClose, Feature::SessionLoad];
    assert_eq!(a.info.advertised, advertised);
    let line = wait_log(&mut a.logs, |l| l.message.contains("not used by EVY")).await;
    assert_eq!(line.level, LogLevel::Info);
    assert!(line.message.ends_with(": session_close"), "{line:?}");
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();
    a.conn.close_session(&sid).await.unwrap_err();
    // The agent would refuse this prompt had it been told to close the session.
    let (_, outcome) = collect(a.conn.prompt(&sid, &FX.prompts.still_open)).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    a.conn.shutdown(t()).await;
}

#[tokio::test]
async fn initialize_fails_when_a_needed_feature_is_not_advertised() {
    let dir = tempfile::tempdir().unwrap();
    let (log, _logs) = LogSink::channel();
    let cmd = command(dir.path(), &["--no-close"]);
    let needs = [Feature::SessionLoad, Feature::SessionClose];
    let err = (AcpConnection::spawn(cmd, log, &acp_settings(), &needs).await).unwrap_err();
    let missing = err.downcast_ref::<MissingFeature>().expect("typed");
    assert_eq!(missing.feature, Feature::SessionClose);
    assert_eq!(missing.agent, FX.agent.name);
    assert_exits(read_pid(dir.path()), FX.timeouts.exit_bound, "the failure").await;
}
