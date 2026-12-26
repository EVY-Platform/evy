//! What a test does as the hook of the running launch: checks, reports and listings.

use super::*;

impl Hook {
    /// The JSON answer; `None` when the route was unreachable or did not answer 200.
    pub(super) async fn send(&self, body: Value) -> Option<Value> {
        let (status, answer) = self.post(&body).await.ok()?;
        (status == 200).then_some(answer)
    }

    pub(super) async fn check(&self, call_id: &str, call: &Value) -> Value {
        self.send(self.check_body(call_id, call))
            .await
            .expect("check answered")
    }

    /// Checks in the background, for a call that waits on the owner.
    pub(super) fn ask(
        &self,
        call_id: &str,
        call: &Value,
    ) -> tokio::task::JoinHandle<Option<Value>> {
        let (hook, body) = (self.clone(), self.check_body(call_id, call));
        tokio::spawn(async move { hook.send(body).await })
    }

    /// Reports the allowed call `allow` completed; `Some` when the engine recorded it.
    pub(super) async fn report(&self, allow: &Value) -> Option<Value> {
        self.report_with(allow, &WIRE["report"]["outcome"], None)
            .await
    }

    pub(super) async fn report_with(
        &self,
        allow: &Value,
        outcome: &Value,
        result: Option<&str>,
    ) -> Option<Value> {
        self.send(report_body(allow, outcome, result)).await
    }

    /// List the browser's pages under the call id `call_id`, as a runtime does, so EVY knows the
    /// open pages' addresses.
    pub(super) async fn list_pages(&self, call_id: &str) {
        self.list_pages_as(call_id, &FX.approvals.open_pages).await;
    }

    /// [`list_pages`](Self::list_pages), when the browser has `pages` open.
    pub(super) async fn list_pages_as(&self, call_id: &str, pages: &Value) {
        let reply = self.check(call_id, call("list_pages")).await;
        assert!(allowed(&reply), "{reply}");
        assert_eq!(reply["result"], wanted_result(), "{reply}");
        let (outcome, pages) = (&WIRE["report"]["outcome"], pages.to_string());
        let listed = self.report_with(&reply, outcome, Some(&pages)).await;
        assert!(listed.is_some());
    }

    pub(super) async fn run(&self, call_id: &str, call: &Value) -> Value {
        let reply = self.check(call_id, call).await;
        assert!(allowed(&reply), "{call_id}: {reply}");
        assert!(self.report(&reply).await.is_some());
        reply
    }
}
