//! The permissions I asked EVY to remember: saving one, listing them and withdrawing one, or all of an
//! account.

use evy_contracts::Denial;

use super::NewGrant;
use crate::api::{Event, RevokeOutcome};
use crate::config::Component;
use crate::engine::Core;
use crate::engine::grants::{GrantId, Refusal};
use crate::engine::launched::CallState;
use crate::engine::texts::TEXT;

impl Core {
    pub(in crate::engine) fn refresh_grants(&mut self) -> bool {
        let owner = self.owner();
        match (self.approvals.store).views(&owner, &self.host_id, self.clock.now_ms()) {
            Ok(views) => {
                self.snap.grants = views;
                true
            }
            Err(e) => {
                self.permissions_failed("reading the saved permissions", e);
                false
            }
        }
    }

    /// A report proves the runtime received the allow for this exact operation.
    pub(in crate::engine) fn save_staged(&mut self, staged: &[NewGrant]) {
        if staged.is_empty() {
            return;
        }
        match (self.approvals.store).remember(staged, self.clock.now_ms()) {
            Ok(_) => {
                self.refresh_grants();
            }
            Err(Refusal::Unavailable(e)) => {
                self.permissions_failed("saving a permission", e);
            }
            Err(refused @ Refusal::Refused(_)) => self.log.warn(
                Component::Engine,
                format!("permission not saved: {refused}"),
            ),
        }
    }

    /// Nothing I allowed for `account` counts any more: no saved permission, none that waits to be
    /// saved, no question and no call that has not run.
    pub(in crate::engine) fn withdraw_account(&mut self, account: &str) {
        let waiting = self.turn.as_ref().map_or_default(|turn| {
            let ops = turn.approvals.ops.iter().map(|entry| &entry.op);
            ops.filter(|op| op.account() == Some(account))
                .map(|op| op.id().to_owned())
                .collect::<Vec<_>>()
        });
        for id in waiting {
            self.close_operation(&id, Denial::UnknownAccount, None);
        }
        let calls = (self.launched.iter_mut()).flat_map(|launched| &mut launched.calls);
        for allowed in calls.filter_map(|call| call.allowed.as_mut()) {
            (allowed.staged).retain(|grant| grant.account.as_deref() != Some(account));
            let on = allowed.detail.as_ref().and_then(|d| d.account.as_deref());
            if on == Some(account) {
                allowed.state = CallState::Served;
            }
        }
        match (self.approvals.store).disconnect(account, self.clock.now_ms()) {
            Ok(_) => {
                self.refresh_grants();
            }
            Err(e) => self.permissions_failed("withdrawing the permissions of an account", e),
        }
    }

    pub(in crate::engine) fn revoke_grant(&mut self, grant: String) {
        let write =
            (self.approvals.store).revoke(&GrantId::from(grant.clone()), self.clock.now_ms());
        // A committed write confirms removal even if reading the other grants fails.
        if write.is_ok() {
            self.snap.grants.retain(|g| g.id != grant);
        }
        let outcome = match write {
            Err(e) => {
                self.permissions_failed("withdrawing a permission", e);
                RevokeOutcome::Failed {
                    message: TEXT.revoke_failed.clone(),
                }
            }
            Ok(false) => RevokeOutcome::Absent,
            Ok(true) if self.refresh_grants() => RevokeOutcome::Revoked,
            Ok(true) => RevokeOutcome::RefreshFailed {
                message: TEXT.refresh_failed.clone(),
            },
        };
        self.emit(Event::GrantRevoked { grant, outcome });
    }
}
