//! A check that does not end within its limit.

use super::*;

#[tokio::test]
async fn a_check_that_runs_out_of_time_is_failed() {
    let late = CheckFault::from(ModelFault::Late).reason();
    let model = (Of::Model, PartId::LocalModel);
    for (held, id) in [(Of::Server, PartId::Ollama), model, (Of::Agent, PI)] {
        let fixture = HostFixture::new();
        let (script, mut asks) = Script::holding(&[held]);
        let opts = limited(id, checked_by(&script));
        let mut host = Host::start(&fixture.dir, &fixture.fakes, opts);
        let mut slow = asks.of(held).await;
        host.clock.advance(limit(id));
        let snap = host.wait_broken(&[id]).await;
        assert_eq!(part(&snap, id).health, failed(&late));
        timeout(TIMING.timeout(), slow.closed())
            .await
            .expect("still checking");
        host.shutdown().await;
    }
}

/// The server was too busy to answer, as it can be while a computer starts.
#[tokio::test]
async fn a_late_server_is_checked_again_once_a_look_finds_it() {
    let fixture = HostFixture::new();
    let (script, mut asks) = Script::holding(&[Of::Server]);
    let opts = limited(PartId::Ollama, checked_by(&script));
    let mut host = Host::start(&fixture.dir, &fixture.fakes, opts);
    let _late = asks.of(Of::Server).await;
    // The next look is due by then too, and finds the server.
    host.clock.advance(limit(PartId::Ollama));
    let again = asks.of(Of::Server).await;
    host.wait_broken(&[PartId::Ollama]).await;
    again.send(Ok(())).unwrap();
    host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(script.checks(Of::Server), 2);
    host.shutdown().await;
}

/// What a look asks a server again: that it answers at all, and that it lists the model.
#[tokio::test]
async fn what_a_look_asks_too_is_checked_again_once_it_passes() {
    let refused = || ModelFault::Refused("it starts".to_owned());
    for (of, id, fault) in [
        (Of::Server, PartId::Ollama, refused()),
        (Of::Model, PartId::LocalModel, ModelFault::ServerLate),
    ] {
        let fixture = HostFixture::new();
        let (script, mut asks) = Script::holding(&[of]);
        let mut host = Host::start(&fixture.dir, &fixture.fakes, checked_by(&script));
        asks.of(of).await.send(Err(fault.into())).unwrap();
        host.wait_broken(&[id]).await;
        host.look();
        asks.of(of).await.send(Ok(())).unwrap();
        host.wait_ready(RuntimeKind::Pi).await;
        host.shutdown().await;
    }
}
