//! What a launch that is over can still reach.

use evy_host::runtime::endpoints::{HookEndpoint, ToolEndpoint};

use super::*;

/// The status EVY answers a call of `tool` with.
async fn call_status(tools: &ToolEndpoint, tool: &str) -> u16 {
    let call = json!({
        "jsonrpc": RPC.jsonrpc,
        "id": FX.tool_request_id,
        "method": MCP.methods.tools_call,
        "params": {"name": tool, "arguments": {}},
    });
    let sent = (reqwest::Client::new().post(tools.url()))
        .header(reqwest::header::AUTHORIZATION, tools.authorization())
        .json(&call)
        .send();
    sent.await.unwrap().status().as_u16()
}

impl Host {
    /// Where the launch that runs now reaches EVY.
    fn launch(&self) -> (HookEndpoint, ToolEndpoint) {
        let hook = &self.observed.hook;
        (hook.current().unwrap(), hook.tools().unwrap())
    }
}

#[tokio::test]
async fn both_tokens_are_new_at_every_launch() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let (hook, tools) = host.launch();
    let (attach, list) = (&WIRE["attach"], &FX.tools.list);
    assert_eq!(call_status(&tools, list).await, 200);
    host.send(Command::RestartRuntime);
    wait_until("a new Pi", || fixture.fakes.pi.starts() == 2).await;
    host.wait_ready(RuntimeKind::Pi).await;
    let (next_hook, next_tools) = host.launch();
    assert_ne!(next_hook.token(), hook.token());
    assert_ne!(next_tools.authorization(), tools.authorization());
    let unauthorized = 401;
    let asked = evy_host::runtime::fake::hook_post(&hook, attach).await;
    assert_eq!(asked.unwrap().0, unauthorized);
    assert_eq!(call_status(&tools, list).await, unauthorized);
    assert_eq!(call_status(&next_tools, list).await, 200);
    host.shutdown().await;
}
