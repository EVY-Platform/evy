//! A fix goes on where it was when EVY starts again.

use super::*;

#[tokio::test]
async fn a_restart_continues_a_fix_and_does_not_retry_a_spent_step() {
    let mut bench = Bench::new(&all_of_ollama());
    bench.checks.breaks(OLLAMA);
    let mut host = bench.start();
    bench.run_of(OLLAMA, FixKind::Install).await.fails("one");
    bench.run_of(OLLAMA, FixKind::StartAgain).await.fails("two");
    let run = bench.run_of(OLLAMA, FixKind::Reinstall).await;
    let before = host.fix("two are spent", |m| record(m).len() == 2).await;
    host.shutdown().await;
    drop(run);

    let mut host = bench.start();
    bench.run_of(OLLAMA, FixKind::PutBack).await.fails("four");
    let told = host.offers(&["try_again"]).await;
    assert_eq!(told.id, before.id);
    let expected = [
        line(FixKind::Install, &failed("one")),
        line(FixKind::StartAgain, &failed("two")),
        line(FixKind::Reinstall, &failed(&texts().record.interrupted)),
        line(FixKind::PutBack, &failed("four")),
    ];
    assert_eq!(record(&told), expected);
    host.shutdown().await;

    // Nothing is left, and a new start is no reason to try it all again.
    let mut host = bench.start();
    host.wait_snap("it failed again", |s| {
        matches!(s.blocked, Some(Blocked::Failed { .. }))
    })
    .await;
    host.held_then_withdrawn().await;
    assert_eq!(fixes_in(&host.snap()), [told]);
    bench.end(host).await;
}

#[tokio::test]
async fn a_step_in_hand_at_a_restart_counts_as_spent() {
    let mut bench = Bench::new(&[(OLLAMA, FixKind::Install)]);
    bench.checks.breaks(OLLAMA);
    let mut host = bench.start();
    let run = bench.run().await;
    host.offers(&[STOP]).await;
    host.shutdown().await;
    drop(run);

    let mut host = bench.start();
    let told = host.offers(&["try_again"]).await;
    let interrupted = failed(&texts().record.interrupted);
    assert_eq!(record(&told)[0], line(FixKind::Install, &interrupted));
    host.press(&told, "try_again");
    let run = bench.run().await;
    host.shutdown().await;
    drop(run);

    // The check comes first: it did what it was for.
    bench.checks.works(OLLAMA);
    let mut host = bench.start();
    assert_eq!(
        host.fixed().await.text,
        named(&texts().works_again, "Ollama")
    );
    host.wait_ready(RuntimeKind::Pi).await;
    bench.end(host).await;
}
