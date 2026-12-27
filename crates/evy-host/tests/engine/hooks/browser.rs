//! The browser tools: what their calls come to when what they need is not there.

use super::*;

#[tokio::test]
async fn hooks_a_browser_call_without_the_server_is_refused_with_its_reason() {
    for kind in RuntimeKind::ALL {
        let fixture = HostFixture::new();
        for fake in [&fixture.fakes.pi, &fixture.fakes.hermes] {
            fake.lose_browser_server("npm could not install it");
            fake.hold_turns().unwrap();
        }
        let mut host = fixture.ready_on(kind).await;
        let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
        let page = hook.check("page", call("list_pages")).await;
        assert!(denied(&page, reason("no_browser_tools")), "{page}");
        // The task goes on without them.
        for fake in [&fixture.fakes.pi, &fixture.fakes.hermes] {
            fake.release_turns().unwrap();
        }
        let ended = host.finish(&chat).await;
        assert!(ended.error.is_none(), "{ended:?}");
        host.shutdown().await;
    }
}
