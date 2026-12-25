//! What EVY uses of an agent: the features its version has, whatever the agent advertises.

use evy_contracts::ACP;
use evy_host::acp::{Unfit, UnfitInstall};

use super::*;

/// One that says it has nothing is used as its version allows, and one that says it has all is not
/// used beyond that.
#[tokio::test]
async fn what_the_agent_advertises_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let silent = Feature::ALL.map(|feature| ["--without", feature.as_str()]);
    let silent: Vec<&str> = silent.into_iter().flatten().collect();
    let a = spawn_with(dir.path(), &silent, Feature::ALL.into_iter().collect()).await;
    assert_eq!(a.info.advertised, []);
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();
    // The refusal is the agent's own: it was asked.
    let refused = a.conn.close_session(&sid).await.unwrap_err();
    assert!(refused.is::<evy_host::acp::AgentError>(), "{refused:#}");
    a.conn.shutdown(t()).await;

    let a = spawn(dir.path(), &[]).await;
    assert_eq!(a.info.advertised, Feature::ALL);
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();
    a.conn.load_session(&sid, &FX.cwd).await.unwrap();
    a.conn.close_session(&sid).await.unwrap_err();
    a.conn.shutdown(t()).await;
}

#[tokio::test]
async fn list_and_close_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn_with(dir.path(), &[], Feature::ALL.into_iter().collect()).await;
    let s1 = a.conn.new_session(&FX.cwd).await.unwrap();
    let s2 = a.conn.new_session(&FX.cwd).await.unwrap();
    assert_ne!(s1, s2);
    let listed = a.conn.list_sessions().await.unwrap();
    assert!(
        listed.contains(&s1) && listed.contains(&s2),
        "{listed:?} lacks {s1} or {s2}"
    );
    a.conn.close_session(&s1).await.unwrap();
    // A closed session must be loaded again before it can be prompted.
    let (_, outcome) = collect(a.conn.prompt(&s1, &FX.prompts.hi)).await;
    assert!(matches!(outcome, TurnOutcome::Failed(_)), "{outcome:?}");
    a.conn.load_session(&s1, &FX.cwd).await.unwrap();
    let (_, outcome) = collect(a.conn.prompt(&s1, &FX.prompts.hi)).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    a.conn.shutdown(t()).await;
}

#[tokio::test]
async fn a_call_the_version_lacks_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn_with(dir.path(), &[], Features::default()).await;
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();
    let close = a.conn.close_session(&sid).await.unwrap_err().to_string();
    assert!(close.contains("session_close"), "{close}");
    let load = a.conn.load_session(&sid, &FX.cwd).await.unwrap_err();
    assert!(load.to_string().contains("session_load"), "{load:#}");
    // The agent would refuse this prompt had it been told to close the session.
    let (_, outcome) = collect(a.conn.prompt(&sid, &FX.prompts.still_open)).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    a.conn.shutdown(t()).await;
}

#[tokio::test]
async fn initialize_fails_when_the_agent_speaks_another_protocol_version() {
    let dir = tempfile::tempdir().unwrap();
    let (log, _logs) = LogSink::channel();
    let cmd = command(dir.path(), &["--other-protocol"]);
    let settings = acp_settings();
    let spawned = AcpConnection::spawn(cmd, log, &settings, Features::default());
    let err = spawned.await.unwrap_err();
    let unfit = err.downcast_ref::<UnfitInstall>().expect("typed");
    assert_eq!(unfit.agent, FX.agent.name);
    let other = u32::from(ACP.protocol_version) + 1;
    assert_eq!(unfit.why, Unfit::Protocol(other));
    assert_exits(read_pid(dir.path()), FX.timeouts.exit_bound, "the failure").await;
}
